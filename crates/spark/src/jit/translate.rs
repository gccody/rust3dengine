//! Bytecode to Cranelift IR, and the code memory it is compiled into.
//!
//! Each compiled function becomes two machine functions:
//!
//! * the **internal** function (Cranelift's `tail` calling convention),
//!   called by other machine code and by the host-entry wrapper:
//!   `(ctx, base, fuel, depth_left, entry, retp, plain params...) ->
//!   (fuel_left, plain result...)`. A negative `fuel_left` means the
//!   function left machine code (deoptimized or faulted) and the caller
//!   must unwind (see `docs/spark/jit.md`).
//! * the **host-entry** wrapper (the platform's C convention) the
//!   interpreter calls through [`super::enter`]:
//!   `(ctx, base, fuel, depth_left, entry) -> fuel_left`, which stores a
//!   plain result into `ctx.ret`.
//!
//! `entry` 0 is a native call (plain parameters arrive in machine
//! registers); `entry` k ≥ 1 enters at the k-th entry point of the
//! function (pc 0, then the loop headers) with every register in the
//! register file, used by the interpreter (call or on-stack replacement).
//!
//! Plain values live in Cranelift variables, one per (register, class,
//! component); the register file is updated only where something else may
//! read it (helpers, calls, side exits). The per-register state the
//! translator tracks (`Rs`) and the block entry states computed by
//! [`analysis`] keep two invariants: a register cached in variables either
//! matches memory (`clean`) or memory holds some plain value of no
//! importance (`dirty`); and a register whose memory may hold a heap value
//! is never overwritten by machine code without dropping that value first.

use super::analysis::{self, Ab, Analysis, Class, Locs, Plan, Use};
use super::ctx::{
    self, OFF_CRITICAL, OFF_EXIT_BASE, OFF_EXIT_FUEL, OFF_EXIT_FUNC, OFF_EXIT_KIND, OFF_EXIT_PC,
    OFF_EXIT_SOFT, OFF_GLOBALS, OFF_PANICKED, OFF_RET, OFF_SCRATCH, OFF_SELF, OFF_STACK_FLOOR,
    OFF_TABLE, OFF_ZERO, PAYLOAD, PAYLOAD_BOOL, PAYLOAD_F32, SLOT, TAG_ARRAY, TAG_BOOL, TAG_ENTITY,
    TAG_ENUM, TAG_FIRST_HEAP, TAG_FLOAT, TAG_INT, TAG_QUAT, TAG_STRUCT, TAG_UNIT, TAG_VEC2,
    TAG_VEC3,
};
use super::helpers::Helpers;
use super::layout::{self, Layout};
use crate::builtins::Builtin;
use crate::bytecode::{Function, Instr, Module, Reg};
use crate::value::Value;
use cranelift_codegen::control::ControlPlane;
use cranelift_codegen::ir::condcodes::{FloatCC, IntCC};
use cranelift_codegen::ir::{
    self, AbiParam, BlockArg, InstBuilder, JumpTableData, MemFlagsData, Signature, UserFuncName,
    types,
};
use cranelift_codegen::isa::{CallConv, OwnedTargetIsa};
use cranelift_codegen::settings::{self, Configurable};
use cranelift_frontend::{FunctionBuilder, FunctionBuilderContext, Variable};
use cranelift_jit::{JITBuilder, JITModule};
use cranelift_module::{FuncId, Linkage, Module as _, ModuleReloc};
use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

const NOARGS: &[BlockArg] = &[];

/// Most machine values a function may take as plain parameters.
const MAX_PARAM_VALUES: usize = 48;

/// Most dirty registers a side exit writes back. Every exit stores the
/// live dirty registers, so without a bound code size would grow with
/// (guards × live registers); past it, the translator writes registers
/// back in the hot path instead (each definition at most once), keeping
/// code size linear in the function's length.
const MAX_DIRTY: usize = 16;

/// Largest pure expression one cold block recomputes for one value (see
/// [`Cold`]); a larger one is passed to the cold block. Besides, what all
/// cold blocks of a function recompute stays below the function's IR
/// instruction count (see `Tr::anchor_regs`): together, cold blocks at
/// most double the code, whatever its shape, while values that few cold
/// blocks need are not forced into registers early.
const MAX_RECOMPUTE: usize = 64;

fn flags() -> MemFlagsData {
    MemFlagsData::trusted()
}

/// `SPARK_JIT_DUMP=1`: print the IR and code size of every compiled
/// function to stderr.
pub(super) fn dump_enabled() -> bool {
    static DUMP: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *DUMP.get_or_init(|| std::env::var("SPARK_JIT_DUMP").is_ok_and(|v| !v.is_empty() && v != "0"))
}

/// `SPARK_JIT_DUMP=asm`: the dump also lists the machine code.
fn dump_asm() -> bool {
    std::env::var("SPARK_JIT_DUMP").is_ok_and(|v| v == "asm")
}

/// The Cranelift JIT module of one Spark module, with reusable contexts.
pub(super) struct Backend {
    jit: JITModule,
    /// The same target with Cranelift's optimizations off (see
    /// [`CODE_PER_IR`], [`SLOW_CODEGEN`]).
    isa_plain: OwnedTargetIsa,
    /// Every compile uses `isa_plain` from now on.
    pub plain: bool,
    /// Time spent generating code so far (see [`MODULE_CODEGEN`]).
    pub codegen: Duration,
    /// Code allowed per function: per IR instruction and besides
    /// ([`CODE_PER_IR`], [`CODE_SLACK`]; fields so tests can lower them).
    pub code_cap: (usize, usize),
    /// Functions compiled again without optimizations because their
    /// optimized code was too large.
    pub replans: usize,
    cx: cranelift_codegen::Context,
    fcx: FunctionBuilderContext,
    /// The largest IR built since the contexts were last made (see
    /// [`KEEP_CONTEXT_IR`]).
    pub last_ir: usize,
    host_cc: CallConv,
    next: u64,
    /// Bytes of machine code generated so far.
    pub code_bytes: usize,
    /// Code memory taken so far, what the code budgets count
    /// ([`MODULE_CODE`], [`PROCESS_CODE`]): each function's code and its
    /// host-entry wrapper are made executable together, which starts a
    /// fresh page-aligned mapping, so each costs whole pages
    /// ([`code_charge`]).
    pub mem_bytes: usize,
    /// IR instructions compiled so far (see [`MODULE_IR`]).
    pub ir_total: usize,
    /// Guards left out because a fact from earlier in the function
    /// already proved them (counted while translating, refused functions
    /// included; see `JitStats::fact_hits`).
    pub fact_hits: usize,
    /// Loops compiled with hoisted guards (see `JitStats::hoisted_loops`).
    pub hoisted_loops: usize,
    /// Loops compiled in two copies (see `JitStats::versioned_loops`).
    pub versioned_loops: usize,
    /// Facts carried into blocks (see `JitStats::facts_carried`).
    pub facts_carried: usize,
    /// Map instructions translated to calls of their lean helpers
    /// (counted like `fact_hits`; see `JitStats::map_helpers`).
    pub map_helpers: usize,
    /// Allocations, `push` and `pop` translated to calls of their lean
    /// helpers (see `JitStats::alloc_helpers`).
    pub alloc_helpers: usize,
    /// `Move`s of heap values translated to calls of `jit_move` (see
    /// `JitStats::move_helpers`).
    pub move_helpers: usize,
    /// Functions compiled so far (see [`MODULE_FUNCTIONS`]).
    pub functions: usize,
    /// A compile failed midway (or panicked): the contexts may be
    /// inconsistent, so nothing is compiled any more.
    pub broken: bool,
}

/// Most IR instructions of one compiled function. Code generation costs
/// about 1.5–3.5 µs per IR instruction (register allocation dominates),
/// so this bounds one compile (analysis, translation and code generation)
/// to about 30 ms whatever the script; larger functions stay interpreted.
/// Real hot functions are far smaller (the n-body benchmark's `advance`:
/// 3200).
pub(super) const MAX_IR: usize = 8_000;

/// Most IR instructions compiled per module over its lifetime (with
/// [`MAX_IR`], bounds the total compile time a script can cause, and the
/// code memory: roughly 10 bytes of machine code per IR instruction).
pub(super) const MODULE_IR: usize = 400_000;

/// Most functions compiled per module. Each compile maps its own code
/// pages (cranelift-jit finalizes every function separately), so this
/// bounds the memory mappings a script can cause.
pub(super) const MODULE_FUNCTIONS: usize = 2048;

/// Most bytes of machine code per IR instruction of one function (plus
/// [`CODE_SLACK`]). Optimized code takes 5–15; past this ratio the
/// optimizer has duplicated code, and the function is compiled again
/// without optimizations, whose output is linear in the IR (and
/// refused if that is still too large).
pub(super) const CODE_PER_IR: usize = 40;

/// Code any function may have besides [`CODE_PER_IR`].
const CODE_SLACK: usize = 16 << 10;

/// Most code memory per module over its lifetime (whole pages, see
/// [`code_charge`]); further functions stay interpreted.
pub(super) const MODULE_CODE: usize = 16 << 20;

/// Most code memory live in the process (whole pages, see [`code_charge`];
/// every module of every VM, hot reloads included: freed with its module);
/// further functions stay interpreted.
const PROCESS_CODE: usize = 256 << 20;

/// The code memory a function of `size` bytes of machine code costs,
/// with its host-entry wrapper (at most [`WRAPPER_MAX`] bytes):
/// cranelift-jit maps each function's code, page-aligned, when it makes
/// it executable, and the wrapper either fits in the rest of the last page
/// or takes one more.
fn code_charge(size: usize) -> usize {
    let page = page_size();
    size.next_multiple_of(page) + WRAPPER_MAX.next_multiple_of(page)
}

/// Most bytes of machine code of a host-entry wrapper (it is a fixed,
/// short sequence: a call and a store of the result). The Windows x64
/// calling convention passes only four arguments in registers and makes the
/// wrapper spill the rest to the stack: CI measured up to 279 bytes there,
/// within 256 elsewhere. Either way it costs one page of code memory.
const WRAPPER_MAX: usize = 512;

/// The memory page size (code memory is mapped in whole pages).
pub(super) fn page_size() -> usize {
    static PAGE: std::sync::OnceLock<usize> = std::sync::OnceLock::new();
    *PAGE.get_or_init(|| {
        #[cfg(unix)]
        {
            // SAFETY: `sysconf` only reads a system constant.
            let p = unsafe { libc::sysconf(libc::_SC_PAGESIZE) };
            usize::try_from(p)
                .ok()
                .filter(|p| p.is_power_of_two())
                .unwrap_or(1 << 16)
        }
        #[cfg(not(unix))]
        {
            4096
        }
    })
}

/// Code memory live in the process (see [`PROCESS_CODE`]).
static LIVE_CODE: AtomicUsize = AtomicUsize::new(0);

/// One code generation slower than this switches the module to
/// unoptimized code generation (`Backend::plain`), whose time is linear in
/// the IR: optimized code generation takes at most a few milliseconds
/// for a function within [`MAX_IR`].
const SLOW_CODEGEN: Duration = Duration::from_millis(50);

/// Most code generation time per module; further functions stay
/// interpreted. With [`MAX_IR`] and [`SLOW_CODEGEN`] this bounds what any
/// script can make the compiler spend.
const MODULE_CODEGEN: Duration = Duration::from_secs(2);

/// Largest native frame of a compiled function (bytes); well below
/// `stack::RESERVE`.
const MAX_FRAME: usize = 64 << 10;

/// Most `variables × blocks` of one compile. Cranelift's SSA builder
/// keeps, per variable, a map indexed by block (4 bytes per entry), so
/// this bounds that memory to 16 MiB; the translation stops as soon as it
/// is exceeded.
const MAX_VAR_BLOCKS: usize = 4 << 20;

/// Most SSA values of one compile (instruction results and block
/// parameters; the latter are not counted by [`MAX_IR`]).
const MAX_VALUES: usize = 6 * MAX_IR;

/// Why [`compile`] produced no code.
#[derive(Debug)]
pub(super) enum Refusal {
    /// Translate again with a stack check in the prologue (see
    /// [`compile`]); never leaves this module.
    BigFrame,
    /// The function is too large, or the module's budget is spent: a
    /// limit, not a fault.
    Limit(String),
    /// The function could not be translated although the analysis
    /// accepted it (a JIT bug); others still can be.
    Function(String),
    /// The backend failed midway; it must not be used again.
    Backend(String),
}

impl From<String> for Refusal {
    fn from(e: String) -> Self {
        Refusal::Function(e)
    }
}

impl std::fmt::Debug for Backend {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Backend")
            .field("code_bytes", &self.code_bytes)
            .finish_non_exhaustive()
    }
}

impl Backend {
    /// A backend for the host CPU, or why there is none.
    pub(super) fn new() -> Result<Self, String> {
        if !ctx::layout_matches() {
            return Err("unexpected value layout".to_string());
        }
        let mut fb = settings::builder();
        let set = |fb: &mut settings::Builder, k: &str, v: &str| {
            fb.set(k, v).map_err(|e| format!("setting {k}={v}: {e}"))
        };
        set(&mut fb, "opt_level", "speed")?;
        set(&mut fb, "use_colocated_libcalls", "false")?;
        set(
            &mut fb,
            "is_pic",
            if cfg!(target_arch = "x86_64") {
                "true"
            } else {
                "false"
            },
        )?;
        set(
            &mut fb,
            "enable_verifier",
            if cfg!(debug_assertions) {
                "true"
            } else {
                "false"
            },
        )?;
        // Frames are small, but a guard-page probe keeps a large one from
        // jumping over the stack guard; inline, so no libcall is needed.
        let _ = set(&mut fb, "enable_probestack", "true");
        let _ = set(&mut fb, "probestack_strategy", "inline");
        let mut plain = fb.clone();
        set(&mut plain, "opt_level", "none")?;
        let isa = cranelift_native::builder()
            .map_err(|e| e.to_string())?
            .finish(settings::Flags::new(fb))
            .map_err(|e| e.to_string())?;
        let isa_plain = cranelift_native::builder()
            .map_err(|e| e.to_string())?
            .finish(settings::Flags::new(plain))
            .map_err(|e| e.to_string())?;
        let host_cc = isa.default_call_conv();
        let jit = JITModule::new(JITBuilder::with_isa(
            isa,
            cranelift_module::default_libcall_names(),
        ));
        let cx = jit.make_context();
        Ok(Self {
            jit,
            isa_plain,
            plain: false,
            codegen: Duration::ZERO,
            code_cap: (CODE_PER_IR, CODE_SLACK),
            replans: 0,
            cx,
            fcx: FunctionBuilderContext::new(),
            last_ir: 0,
            host_cc,
            next: 0,
            code_bytes: 0,
            mem_bytes: 0,
            ir_total: 0,
            fact_hits: 0,
            hoisted_loops: 0,
            versioned_loops: 0,
            facts_carried: 0,
            map_helpers: 0,
            alloc_helpers: 0,
            move_helpers: 0,
            functions: 0,
            broken: false,
        })
    }

    /// Releases the code memory.
    ///
    /// # Safety
    ///
    /// No machine code of this backend may run or be called afterwards.
    pub(super) unsafe fn free(self) {
        LIVE_CODE.fetch_sub(self.mem_bytes, Ordering::Relaxed);
        // SAFETY: forwarded to the caller.
        unsafe { self.jit.free_memory() };
    }

    /// Generates code for the function in `cx` (with `isa_plain` if
    /// `plain`); returns its size.
    fn codegen(&mut self, plain: bool) -> Result<usize, String> {
        let isa: &dyn cranelift_codegen::isa::TargetIsa = if plain {
            &*self.isa_plain
        } else {
            self.jit.isa()
        };
        match self.cx.compile(isa, &mut ControlPlane::default()) {
            Ok(c) => Ok(c.code_info().total_size as usize),
            Err(e) => Err(format!("code generation failed: {:?}", e.inner)),
        }
    }

    /// Reserves `bytes` of the process-wide code budget.
    fn reserve_code(bytes: usize) -> bool {
        let before = LIVE_CODE.fetch_add(bytes, Ordering::Relaxed);
        if before.saturating_add(bytes) > PROCESS_CODE {
            LIVE_CODE.fetch_sub(bytes, Ordering::Relaxed);
            return false;
        }
        true
    }

    fn fresh_name(&mut self, what: &str) -> String {
        self.next += 1;
        format!("spark_{what}_{}", self.next)
    }
}

/// A compiled function.
pub(super) struct Compiled {
    pub internal: usize,
    pub host_entry: usize,
    pub entries: Vec<u32>,
    /// Native stack bytes one activation takes (see [`native_frame`]).
    pub frame: usize,
}

/// Whether `f` calls Spark functions (natively, so its frame is not the
/// last one on the native stack).
fn makes_calls(f: &Function) -> bool {
    f.code.iter().any(|i| matches!(i, Instr::Call { .. }))
}

/// Native stack bytes one activation of a function takes: its frame below
/// the frame pointer, the frame pointer and return address, and the
/// stack arguments its caller pushes (integer arguments past the sixth
/// and float arguments past the eighth, 8 bytes each, 16-byte aligned).
fn native_frame(to_fp: usize, sig: &Signature) -> usize {
    let (mut ints, mut floats) = (0usize, 0usize);
    for p in &sig.params {
        if p.value_type.is_float() {
            floats += 1;
        } else {
            ints += 1;
        }
    }
    let stack_args = (ints.saturating_sub(6) + floats.saturating_sub(8)) * 8;
    to_fp + 16 + stack_args.next_multiple_of(16)
}

/// The Cranelift type of each machine value of a class.
fn class_types(k: Class) -> &'static [ir::Type] {
    use types::{F32, F64, I8, I64};
    match k {
        Class::Bool => &[I8],
        Class::Int | Class::Entity => &[I64],
        Class::Float => &[F64],
        Class::Vec2 => &[F32, F32],
        Class::Vec3 => &[F32, F32, F32],
        Class::Quat => &[F32, F32, F32, F32],
    }
}

fn class_tag(k: Class) -> u8 {
    match k {
        Class::Bool => TAG_BOOL,
        Class::Int => TAG_INT,
        Class::Float => TAG_FLOAT,
        Class::Vec2 => TAG_VEC2,
        Class::Vec3 => TAG_VEC3,
        Class::Quat => TAG_QUAT,
        Class::Entity => TAG_ENTITY,
    }
}

/// Offset of machine value `i` of a class in an unboxed array element.
fn raw_offset(k: Class, i: usize) -> i32 {
    match k {
        Class::Vec2 | Class::Vec3 | Class::Quat => 4 * i as i32,
        _ => 0,
    }
}

/// Bytes of an unboxed array element of class `k` (its `ArrayKind`'s
/// element size).
fn raw_size(k: Class) -> i64 {
    match k {
        Class::Bool => 1,
        Class::Int | Class::Float | Class::Entity | Class::Vec2 => 8,
        Class::Vec3 => 12,
        Class::Quat => 16,
    }
}

/// The `ArrayKind` discriminant of arrays storing class `k` unboxed (the
/// kinds are numbered like the value tags).
fn raw_kind(k: Class) -> u8 {
    class_tag(k)
}

/// The `ArrayKind` discriminant of arrays of boxed values.
const KIND_VALUES: u8 = 0;

/// Where the array of a container access lives.
#[derive(Clone, Copy, Debug)]
enum ArrSrc {
    /// In a register of the frame.
    Reg(usize),
    /// In a global (index checked against the module).
    Global(u16),
}

/// What happens when a guard fails.
#[derive(Clone, Copy, Debug)]
enum Fail {
    /// Leave machine code before the instruction at this pc.
    Exit(usize),
    /// Branch to this block (a slow path through a helper).
    Slow(ir::Block),
    /// Leave machine code after the instruction at this pc, which its
    /// helper has already run (before `pc + 1`, with the fuel of a run
    /// that completed `pc`). Only in a slow path, after the helper.
    After(usize),
}

/// Whether Cranelift treats `inst` as pure (free to place anywhere, see
/// `Cold`): one result, no memory access, call, trap or other effect.
fn pure_inst(dfg: &ir::DataFlowGraph, inst: ir::Inst) -> bool {
    let op = dfg.insts[inst].opcode();
    dfg.inst_results(inst).len() == 1
        && !op.can_load()
        && !op.can_store()
        && !op.is_call()
        && !op.can_trap()
        && !op.other_side_effects()
        && !op.is_branch()
}

/// Offset of machine value `i` of a class in a slot.
fn comp_offset(k: Class, i: usize) -> i32 {
    match k {
        Class::Vec2 | Class::Vec3 | Class::Quat => PAYLOAD_F32 + 4 * i as i32,
        Class::Bool => PAYLOAD_BOOL,
        _ => PAYLOAD,
    }
}

/// Whether the internal function of `f` takes a result slot (`retp`): only
/// functions whose result lives in memory (heap values and `unit`) do. A
/// plain result comes back in machine registers, so leaving the slot out
/// keeps one more argument in a machine register (x86-64 passes six).
fn has_retp(f: &Function) -> bool {
    Class::of(&f.ret).is_none()
}

/// Number of fixed (non-argument) parameters of the internal function of
/// `f`: `ctx, base, fuel, depth_left, entry` and maybe `retp`.
fn fixed_params(f: &Function) -> usize {
    5 + usize::from(has_retp(f))
}

/// Signature of the internal function of `f`.
fn internal_sig(f: &Function) -> Signature {
    let mut sig = Signature::new(CallConv::Tail);
    for _ in 0..fixed_params(f) {
        sig.params.push(AbiParam::new(types::I64));
    }
    for ty in &f.params {
        if let Some(k) = Class::of(ty) {
            for t in class_types(k) {
                sig.params.push(AbiParam::new(*t));
            }
        }
    }
    sig.returns.push(AbiParam::new(types::I64));
    if let Some(k) = Class::of(&f.ret) {
        for t in class_types(k) {
            sig.returns.push(AbiParam::new(*t));
        }
    }
    sig
}

/// Compiles function `fidx` of `module` from its analysis `an` (made
/// with `inline` = [`layout::layout`]`().is_some()`).
///
/// A function that makes calls and whose native frame is larger than
/// `stack::FRAME_UNIT` must check the native stack floor in its prologue
/// (see `jit::enter`); the frame size is only known after code generation,
/// so such a function is translated a second time with the check.
pub(super) fn compile<C>(
    be: &mut Backend,
    module: &Module<C>,
    fidx: usize,
    an: &Analysis,
    h: &Helpers,
) -> Result<Compiled, Refusal> {
    let r = match compile_once(be, module, fidx, an, h, false) {
        Err(Refusal::BigFrame) => compile_once(be, module, fidx, an, h, true),
        r => r,
    };
    // The contexts keep the capacity of the largest function compiled so
    // far, for reuse; after a large one, give it back.
    if be.last_ir > KEEP_CONTEXT_IR {
        be.cx = be.jit.make_context();
        be.fcx = FunctionBuilderContext::new();
        be.last_ir = 0;
    }
    r
}

/// What one translation attempt counted (see [`Backend`]).
#[derive(Debug)]
struct Built {
    hits: usize,
    maps: usize,
    allocs: usize,
    moves: usize,
    versioned: usize,
    hoisted: usize,
    carried: usize,
}

/// IR instructions up to which a compile keeps the compiler contexts'
/// memory for the next one (see [`compile`]).
pub(super) const KEEP_CONTEXT_IR: usize = 1500;

fn compile_once<C>(
    be: &mut Backend,
    module: &Module<C>,
    fidx: usize,
    an: &Analysis,
    h: &Helpers,
    stack_check: bool,
) -> Result<Compiled, Refusal> {
    if be.broken {
        return Err(Refusal::Backend("backend unusable".to_string()));
    }
    let f = module
        .functions
        .get(fidx)
        .ok_or_else(|| "no such function".to_string())?;
    let lay = layout::layout();
    if an.inline != lay.is_some() {
        return Err(Refusal::Function("stale analysis".to_string()));
    }
    if be.ir_total >= MODULE_IR
        || be.functions >= MODULE_FUNCTIONS
        || be.mem_bytes >= MODULE_CODE
        || be.codegen >= MODULE_CODEGEN
    {
        return Err(Refusal::Limit("module compile budget spent".to_string()));
    }
    if f.params.len() > an.nregs {
        return Err("more parameters than registers".to_string().into());
    }
    let plain_values: usize = f
        .params
        .iter()
        .filter_map(Class::of)
        .map(Class::width)
        .sum();
    if plain_values > MAX_PARAM_VALUES {
        return Err(Refusal::Limit("too many parameters".to_string()));
    }
    let sig = internal_sig(f);
    let name = be.fresh_name("fn");
    // Past this point a failure may leave the contexts or the code module
    // half-updated: the backend is retired (`Refusal::Backend`) unless the
    // failure is a clean refusal before code generation.
    let id = be
        .jit
        .declare_function(&name, Linkage::Local, &sig)
        .map_err(|e| Refusal::Backend(e.to_string()))?;
    be.cx.func.signature = sig.clone();
    be.cx.func.name = UserFuncName::user(0, id.as_u32());
    let host_cc = be.host_cc;
    let tcfg = be.jit.target_config();
    // With loop copies first; if that goes over a size limit, once more
    // without them (both attempts count against the module's budget).
    let mut versioning = !an.loops.is_empty();
    let ir_insts = loop {
        let built = {
            let self_ref = be.jit.declare_func_in_func(id, &mut be.cx.func);
            let mut b = FunctionBuilder::new(&mut be.cx.func, &mut be.fcx);
            let (r, over, stats) = {
                let mut t = Tr::new(
                    &mut b, module, f, fidx, an, h, self_ref, host_cc, lay, versioning,
                );
                t.stack_check = stack_check;
                let r = t.build();
                let hoisted = t
                    .versions
                    .iter()
                    .filter(|v| {
                        an.loops
                            .get(v.plan)
                            .is_some_and(|p| !p.arrays.is_empty() || p.no_critical)
                    })
                    .count();
                let stats = Built {
                    hits: t.fact_hits,
                    maps: t.map_helpers,
                    allocs: t.alloc_helpers,
                    moves: t.move_helpers,
                    versioned: t.versions.len(),
                    hoisted,
                    carried: t.facts_carried,
                };
                (r, t.over, stats)
            };
            if r.is_ok() {
                b.seal_all_blocks();
                b.finalize(tcfg);
            }
            (
                r.map_err(|e| {
                    if over {
                        Refusal::Limit(e)
                    } else {
                        Refusal::Function(e)
                    }
                }),
                stats,
            )
        };
        let (built, st) = built;
        // Whatever was built counts against the module's budget, also when
        // the function is refused.
        let ir_insts = be.cx.func.dfg.num_insts();
        be.ir_total += ir_insts;
        be.last_ir = be.last_ir.max(ir_insts);
        be.fact_hits += st.hits;
        be.map_helpers += st.maps;
        be.alloc_helpers += st.allocs;
        be.move_helpers += st.moves;
        match built {
            Ok(()) if ir_insts <= MAX_IR || !versioning => {
                be.versioned_loops += st.versioned;
                be.hoisted_loops += st.hoisted;
                be.facts_carried += st.carried;
                break ir_insts;
            }
            Err(Refusal::Limit(_)) | Ok(()) if versioning && be.ir_total < MODULE_IR => {
                be.jit.clear_context(&mut be.cx);
                be.fcx = FunctionBuilderContext::new();
                be.cx.func.signature = sig.clone();
                be.cx.func.name = UserFuncName::user(0, id.as_u32());
                versioning = false;
            }
            Ok(()) => break ir_insts,
            Err(e) => {
                be.jit.clear_context(&mut be.cx);
                // Drops the SSA builder's per-variable maps (the context is
                // reused).
                be.fcx = FunctionBuilderContext::new();
                return Err(e);
            }
        }
    };
    if ir_insts > MAX_IR {
        be.jit.clear_context(&mut be.cx);
        return Err(Refusal::Limit(format!(
            "too large ({ir_insts} IR instructions)"
        )));
    }
    let dump = dump_enabled();
    if dump {
        eprintln!(
            "spark jit: `{}` (#{fidx})\n{}",
            f.name,
            be.cx.func.display()
        );
        be.cx.set_disasm(dump_asm());
    }
    // Generate the code into the context, check it against the budgets,
    // and only then copy it into executable memory.
    let t0 = Instant::now();
    let orig = (!be.plain).then(|| be.cx.func.clone());
    let cap = ir_insts
        .saturating_mul(be.code_cap.0)
        .saturating_add(be.code_cap.1);
    let mut size = match be.codegen(be.plain) {
        Ok(n) => n,
        Err(e) => {
            be.jit.clear_context(&mut be.cx);
            return Err(Refusal::Backend(e));
        }
    };
    if size > cap
        && let Some(f) = orig
    {
        // The optimizer blew the code up: unoptimized code is linear.
        be.replans += 1;
        be.cx.clear();
        be.cx.func = f;
        if dump {
            be.cx.set_disasm(dump_asm());
        }
        size = match be.codegen(true) {
            Ok(n) => n,
            Err(e) => {
                be.jit.clear_context(&mut be.cx);
                return Err(Refusal::Backend(e));
            }
        };
    }
    let spent = t0.elapsed();
    be.codegen += spent;
    if spent > SLOW_CODEGEN {
        be.plain = true;
    }
    let charge = code_charge(size);
    if size > cap || be.mem_bytes.saturating_add(charge) > MODULE_CODE {
        be.jit.clear_context(&mut be.cx);
        return Err(Refusal::Limit(format!(
            "too much machine code ({size} bytes for {ir_insts} IR instructions)"
        )));
    }
    // The native stack reserve (`stack::RESERVE`) must hold the frame
    // that crosses the floor: larger frames stay interpreted.
    let frame = be.cx.compiled_code().and_then(|c| {
        c.buffer
            .frame_layout()
            .map(|l| native_frame(l.frame_to_fp_offset as usize, &sig))
    });
    let Some(frame) = frame.filter(|&f| f <= MAX_FRAME) else {
        be.jit.clear_context(&mut be.cx);
        return Err(Refusal::Limit(format!("frame too large ({frame:?} bytes)")));
    };
    if !stack_check && frame > super::stack::FRAME_UNIT && makes_calls(f) {
        be.jit.clear_context(&mut be.cx);
        return Err(Refusal::BigFrame);
    }
    if !Backend::reserve_code(charge) {
        be.jit.clear_context(&mut be.cx);
        return Err(Refusal::Limit("process code budget spent".to_string()));
    }
    // Counted from here on (released with the backend).
    be.code_bytes += size;
    be.mem_bytes += charge;
    let defined = match be.cx.compiled_code() {
        Some(c) => {
            let relocs: Vec<ModuleReloc> = c
                .buffer
                .relocs()
                .iter()
                .map(|r| ModuleReloc::from_mach_reloc(r, &be.cx.func, id))
                .collect();
            let align = u64::from(c.buffer.min_alignment);
            be.jit
                .define_function_bytes(id, align, c.code_buffer(), &relocs)
                .map_err(|e| format!("defining code failed: {e}"))
        }
        None => Err("no compiled code".to_string()),
    };
    if let Err(e) = defined {
        be.jit.clear_context(&mut be.cx);
        return Err(Refusal::Backend(e));
    }
    if dump {
        eprintln!(
            "spark jit: `{}`: {size} bytes of machine code, {ir_insts} IR instructions, {} bytecode, codegen {:?}",
            f.name,
            f.code.len(),
            t0.elapsed()
        );
        if let Some(asm) = be.cx.compiled_code().and_then(|c| c.vcode.as_ref()) {
            eprintln!("{asm}");
        }
    }
    be.jit.clear_context(&mut be.cx);

    let host_id = host_wrapper(be, f, id, &sig).map_err(Refusal::Backend)?;
    be.jit
        .finalize_definitions()
        .map_err(|e| Refusal::Backend(format!("finalizing code failed: {e}")))?;
    be.functions += 1;
    let internal = be.jit.get_finalized_function(id) as usize;
    let host_entry = be.jit.get_finalized_function(host_id) as usize;
    Ok(Compiled {
        internal,
        host_entry,
        entries: an.entries.iter().map(|&p| p as u32).collect(),
        frame,
    })
}

/// Builds the host-entry wrapper of `f` (internal function `id`).
fn host_wrapper(
    be: &mut Backend,
    f: &Function,
    id: FuncId,
    isig: &Signature,
) -> Result<FuncId, String> {
    let mut sig = Signature::new(be.host_cc);
    for _ in 0..5 {
        sig.params.push(AbiParam::new(types::I64));
    }
    sig.returns.push(AbiParam::new(types::I64));
    let name = be.fresh_name("entry");
    let hid = be
        .jit
        .declare_function(&name, Linkage::Local, &sig)
        .map_err(|e| e.to_string())?;
    be.cx.func.signature = sig;
    be.cx.func.name = UserFuncName::user(0, hid.as_u32());
    let tcfg = be.jit.target_config();
    {
        let callee = be.jit.declare_func_in_func(id, &mut be.cx.func);
        let mut b = FunctionBuilder::new(&mut be.cx.func, &mut be.fcx);
        let blk = b.create_block();
        b.append_block_params_for_function_params(blk);
        b.switch_to_block(blk);
        let p = b.block_params(blk).to_vec();
        let ctxv = p[0];
        let mut args = vec![p[0], p[1], p[2], p[3], p[4]];
        if has_retp(f) {
            let retp = b.ins().iadd_imm_s(ctxv, i64::from(OFF_RET));
            args.push(retp);
        }
        for ap in isig.params.iter().skip(fixed_params(f)) {
            let z = zero(&mut b, ap.value_type);
            args.push(z);
        }
        let call = b.ins().call(callee, &args);
        let res = b.inst_results(call).to_vec();
        if let Some(k) = Class::of(&f.ret) {
            store_value(&mut b, k, &res[1..], ctxv, OFF_RET);
        }
        b.ins().return_(&res[..1]);
        b.seal_all_blocks();
        b.finalize(tcfg);
    }
    if dump_enabled() {
        eprintln!("{}", be.cx.func.display());
    }
    let r = be.jit.define_function(hid, &mut be.cx);
    // Small and fixed, but counted like any code.
    let n = be
        .cx
        .compiled_code()
        .map_or(0, |c| c.code_info().total_size as usize);
    be.jit.clear_context(&mut be.cx);
    r.map_err(|e| format!("code generation failed: {e:?}"))?;
    // (Its memory was charged with the function's, `code_charge`.)
    debug_assert!(n <= WRAPPER_MAX, "host-entry wrapper of {n} bytes");
    be.code_bytes += n;
    Ok(hid)
}

fn zero(b: &mut FunctionBuilder<'_>, ty: ir::Type) -> ir::Value {
    match ty {
        types::F32 => b.ins().f32const(0.0),
        types::F64 => b.ins().f64const(0.0),
        t => b.ins().iconst(t, 0),
    }
}

/// Stores a plain value (tag and payload) at `p + off`.
fn store_value(b: &mut FunctionBuilder<'_>, k: Class, vals: &[ir::Value], p: ir::Value, off: i32) {
    let tag = b.ins().iconst(types::I8, i64::from(class_tag(k)));
    b.ins().store(flags(), tag, p, off);
    for (i, v) in vals.iter().enumerate() {
        b.ins().store(flags(), *v, p, off + comp_offset(k, i));
    }
}

/// Translator state of one register.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Rs {
    /// Cached in variables of this class.
    k: Option<Class>,
    /// The cached value differs from memory.
    dirty: bool,
    /// Memory may hold a heap value.
    heap: bool,
}

const MEM: Rs = Rs {
    k: None,
    dirty: false,
    heap: true,
};

/// The translator states of all registers, with the set of dirty ones
/// kept alongside (a bit per register), so that what a side exit writes
/// back is found in `O(registers / 64 + dirty)` rather than by scanning
/// every register at every guard.
#[derive(Clone, Debug)]
struct RegStates {
    st: Vec<Rs>,
    /// Bit `r`: `st[r]` is cached and dirty.
    dirty: Vec<u64>,
}

impl RegStates {
    fn new(st: Vec<Rs>) -> Self {
        let mut dirty = vec![0u64; st.len().div_ceil(64)];
        for (r, s) in st.iter().enumerate() {
            if s.k.is_some() && s.dirty {
                dirty[r / 64] |= 1 << (r % 64);
            }
        }
        Self { st, dirty }
    }

    fn set(&mut self, r: usize, s: Rs) {
        if let Some(x) = self.st.get_mut(r) {
            *x = s;
            let bit = 1u64 << (r % 64);
            if s.k.is_some() && s.dirty {
                self.dirty[r / 64] |= bit;
            } else {
                self.dirty[r / 64] &= !bit;
            }
        }
    }

    fn set_dirty(&mut self, r: usize, dirty: bool) {
        if let Some(&x) = self.st.get(r) {
            self.set(r, Rs { dirty, ..x });
        }
    }

    fn set_heap(&mut self, r: usize, heap: bool) {
        if let Some(x) = self.st.get_mut(r) {
            x.heap = heap;
        }
    }

    /// The cached dirty registers, ascending.
    fn dirty_regs(&self) -> impl Iterator<Item = usize> + '_ {
        self.dirty.iter().enumerate().flat_map(|(i, &w)| {
            let mut w = w;
            std::iter::from_fn(move || {
                if w == 0 {
                    return None;
                }
                let b = w.trailing_zeros() as usize;
                w &= w - 1;
                Some(i * 64 + b)
            })
        })
    }
}

impl std::ops::Index<usize> for RegStates {
    type Output = Rs;
    fn index(&self, r: usize) -> &Rs {
        &self.st[r]
    }
}

struct St<'a>(&'a [Rs]);
impl Locs for St<'_> {
    fn reg_class(&self, r: Reg) -> Option<Class> {
        self.0.get(usize::from(r)).and_then(|s| s.k)
    }
}

/// A pending edge: a block to fill with reconciliation code that then
/// jumps to the target.
struct Pending {
    blk: ir::Block,
    target_pc: usize,
}

struct Tr<'a, 'b, 'c, C> {
    b: &'a mut FunctionBuilder<'b>,
    module: &'c Module<C>,
    f: &'c Function,
    fidx: usize,
    an: &'c Analysis,
    h: &'c Helpers,
    self_ref: ir::FuncRef,
    host_cc: CallConv,
    ret: Option<Class>,
    vars: HashMap<(usize, Class), Vec<Variable>>,
    fuel: Variable,
    ctxv: ir::Value,
    basev: ir::Value,
    depthv: ir::Value,
    /// The result slot (`None` for a function with a plain result, see
    /// [`has_retp`]).
    retpv: Option<ir::Value>,
    st: RegStates,
    blocks: Vec<ir::Block>,
    exit_blk: ir::Block,
    fail_blk: ir::Block,
    sigs: HashMap<&'static str, ir::SigRef>,
    /// Fuel to report on side exits instead of the segment arithmetic
    /// (entry stubs, before any segment was charged).
    raw_fuel: Option<ir::Value>,
    /// The rest of the current block is unreachable (after a forced exit).
    dead: bool,
    pc: usize,
    /// Container layout, when container accesses may be inline.
    lay: Option<&'static Layout>,
    /// Per block: registers cached on entry from this index on are clean
    /// there (every incoming edge writes them back), which bounds the
    /// dirty registers at the block's exits by [`MAX_DIRTY`].
    dirty_cut: Vec<usize>,
    /// The last side-exit stub, with the registers (and classes) it
    /// writes back: the next exits writing back the same registers branch
    /// to it, passing the pc, the fuel and the register values as block
    /// arguments (see [`Self::jump_exit`]). Only the last one: a stub
    /// shared across the whole function measurably worsened register
    /// allocation of the hot path.
    exit_stub: Option<(Vec<(usize, Class)>, ir::Block)>,
    /// Inside a cold block: the values the hot branch into it passed (see
    /// [`Cold`]).
    cold: Option<Cold>,
    /// Values computed in the hot path at the current point (passed to a
    /// cold block on an earlier branch of this straight line, so placed
    /// there by Cranelift); see [`Self::anchor_regs`]. Emptied at every
    /// block switch but a guard's continuation.
    anchored: HashSet<ir::Value>,
    /// Pure instructions cold blocks recompute so far (see
    /// [`MAX_RECOMPUTE`]).
    recomputed: usize,
    /// Per slow-path block: what its incoming branches pass (see
    /// [`Self::slow_block`]).
    slow_carry: HashMap<ir::Block, Vec<(usize, Class)>>,
    /// Guard facts valid at the current point (see [`Facts`]).
    facts: Facts,
    /// Per register: bumped at every definition, so that facts keyed on
    /// an older value of the register no longer match.
    gens: Vec<u32>,
    /// SSA variables declared so far (see [`MAX_VAR_BLOCKS`]).
    nvars: usize,
    /// Register states at the end of the nested-interpreter path of the
    /// call being translated (see `Tr::call`).
    after_interp: Option<RegStates>,
    /// The function went over a size limit of one compile
    /// ([`Self::over_limit`]): the translation stops at the next check.
    over: bool,
    /// Guards this function left out thanks to facts (see
    /// [`Backend::fact_hits`]).
    fact_hits: usize,
    /// Map instructions sent to their lean helpers (see
    /// [`Backend::map_helpers`]).
    map_helpers: usize,
    /// Allocations, `push` and `pop` sent to their lean helpers.
    alloc_helpers: usize,
    /// `Move`s sent to `jit_move`.
    move_helpers: usize,
    /// A zero of each machine type (defined in the entry block).
    zeros: [(ir::Type, ir::Value); 4],
    /// The loops compiled in two copies.
    versions: Vec<Version>,
    /// The copy being translated: a version index, and `true` for the
    /// hoisted copy.
    copy: Option<(usize, bool)>,
    /// The facts the pre-header of the hoisted copy being translated
    /// established: they hold everywhere in the copy.
    base: Facts,
    /// Per target block: the meet of the facts on the edges into it
    /// translated so far (see `Tr::entry_facts`).
    incoming: HashMap<ir::Block, Facts>,
    /// Edges are recorded in `incoming` (not while filling the pending
    /// reconciliation blocks, whose edges were recorded already).
    recording: bool,
    /// The last whole-element store had no slow path (its guards were all
    /// proven by loop facts): `analysis::fact_kills` must say so too.
    covered_store: bool,
    /// The hoisted copy lost a pre-header fact where
    /// `analysis::fact_kills` says nothing kills it: the translation is
    /// refused (an inconsistency, i.e. a bug).
    base_lost: bool,
    /// Facts carried into blocks (statistics).
    facts_carried: usize,
    /// The native-call entry checks the native stack floor itself (a
    /// function with calls and a frame over `stack::FRAME_UNIT`, see
    /// [`compile`]).
    stack_check: bool,
    /// The fuel check point at this pc was already tested by the call
    /// before it (`Tr::call` merges it into its result test).
    checked_at: Option<usize>,
}

/// Where an array that facts are about is held: a register (with its
/// definition generation, see `Tr::gens`) or a global.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ArrKey {
    Reg(usize, u32),
    Global(u16),
}

/// A struct that facts are about: element `idx` (a register and its
/// generation) of an array, or the struct in a register.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ElemKey {
    Index(ArrKey, usize, u32),
    Reg(usize, u32),
}

/// An array's guards passed: it is an array of storage kind `kind` that
/// may be read (`write`: written), with this data pointer and length.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct ArrFact {
    key: ArrKey,
    kind: u8,
    write: bool,
    data: ir::Value,
    len: ir::Value,
}

/// A struct's guards passed: fields `0..proven` exist and start at
/// `items` (the struct has `nfields` fields); `unique`: nothing else
/// references it (in-place writes are what copy on write would do).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct ElemFact {
    key: ElemKey,
    items: ir::Value,
    nfields: ir::Value,
    addr: ir::Value,
    proven: usize,
    unique: bool,
    /// Checked as "struct or enum" (`items` depends on which): a write
    /// first checks the tag at `slot` again for a struct.
    enums: bool,
    slot: (ir::Value, i32),
}

/// Field `field` of a struct holds a plain value of class `k`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct FieldFact {
    key: ElemKey,
    field: usize,
    k: Class,
}

/// What the guards already passed on every path to the current point
/// prove (see "Guard facts" and "Facts across blocks" in
/// `docs/spark/jit.md`). They flow forward across block edges and meet
/// (intersect) at joins; what each instruction ends is
/// `analysis::fact_kills`, plus every helper or call
/// (`Tr::call_helper`) and every definition of a register they are keyed
/// on.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
struct Facts {
    arrs: Vec<ArrFact>,
    elems: Vec<ElemFact>,
    fields: Vec<FieldFact>,
    ranges: Vec<RangeFact>,
    /// No write-back sequence is open (`ctx.critical` is 0): inline
    /// stores need not check it.
    no_critical: bool,
}

/// Register `idx` (generation `idx_gen`) holds an index below the length
/// of the array that array fact `arr` is about: a loop's pre-header
/// checked it for every value a counted loop's counter takes (see "Loop
/// versions" in `docs/spark/jit.md`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct RangeFact {
    arr: ArrKey,
    idx: usize,
    idx_gen: u32,
}

impl Facts {
    /// The meet of two fact sets at a join: what both say, with the same
    /// values (so defined in a block dominating both paths).
    fn meet(&mut self, o: &Facts) {
        self.arrs.retain(|f| o.arrs.contains(f));
        self.elems.retain(|f| o.elems.contains(f));
        self.fields.retain(|f| o.fields.contains(f));
        self.ranges.retain(|f| o.ranges.contains(f));
        self.no_critical &= o.no_critical;
    }

    /// Number of facts (for statistics).
    fn count(&self) -> usize {
        self.arrs.len()
            + self.elems.len()
            + self.fields.len()
            + self.ranges.len()
            + usize::from(self.no_critical)
    }

    /// Whether every fact of `base` is still here.
    fn keeps(&self, base: &Facts) -> bool {
        base.arrs.iter().all(|f| self.arrs.contains(f))
            && base.ranges.iter().all(|f| self.ranges.contains(f))
            && (self.no_critical || !base.no_critical)
    }
}

/// A loop compiled in two copies (see `analysis::LoopPlan`): the
/// pre-header that every edge into its header from outside enters, the
/// blocks of the hoisted copy (`a`) and of the plain copy (`b`) for the
/// loop's blocks `header..=last`, and `to_b`, the plain copy's way in.
/// A loop entered at another block `entry` (a `while` loop, entered at
/// its test) is inverted: the edges from outside enter `test`, one more
/// copy of that block, whose edge into the loop goes to the pre-header,
/// so a loop that runs no iteration pays for the test only; `to_b_test`
/// is the plain copy's way in at `entry`.
struct Version {
    plan: usize,
    header: usize,
    entry: usize,
    last: usize,
    pre: ir::Block,
    to_b: ir::Block,
    test: ir::Block,
    to_b_test: ir::Block,
    a: Vec<ir::Block>,
    b: Vec<ir::Block>,
}

/// The register values a cold block (a side exit, a slow path, a call's
/// unwind path) received as block parameters from the hot branch into
/// it, read there in place of the variables they were taken from.
///
/// Why: Cranelift's egraph pass removes pure instructions from the layout
/// and places each again where it is first used, per dominator subtree. A
/// value the hot path needs only later (say `acc` in a run of
/// `acc += i << d` lines, each with a guard) was placed in every cold
/// block that writes it back, recomputing the whole chain each time: code
/// size and compile time grew quadratically with straight-line guards.
/// A value passed on the branch itself is computed once, in the hot
/// block. Passing every value would cost registers in the hot path,
/// though, so only values too expensive to recompute are passed
/// (`Tr::anchor_regs`, [`MAX_RECOMPUTE`]); the rest are recomputed, at a
/// cost bounded per value and per function. The fuel is never passed:
/// its segment arithmetic folds into one addition.
///
/// Parameters alone are not enough: Cranelift removes the parameters of
/// a block with one predecessor (`remove_constant_phis`) before the
/// egraph pass, and the values would be placed in the cold block after
/// all; `Tr::keep_params` gives them a second, never-taken predecessor.
#[derive(Debug, Default)]
struct Cold {
    /// Registers with their class and values at the branch (removed when
    /// redefined).
    regs: Vec<(usize, Class, Vec<ir::Value>)>,
}

type R<T> = Result<T, String>;

impl<'a, 'b, 'c, C> Tr<'a, 'b, 'c, C> {
    #[allow(clippy::too_many_arguments)]
    fn new(
        b: &'a mut FunctionBuilder<'b>,
        module: &'c Module<C>,
        f: &'c Function,
        fidx: usize,
        an: &'c Analysis,
        h: &'c Helpers,
        self_ref: ir::FuncRef,
        host_cc: CallConv,
        lay: Option<&'static Layout>,
        versioning: bool,
    ) -> Self {
        let fuel = b.declare_var(types::I64);
        let blocks = an.blocks.iter().map(|_| b.create_block()).collect();
        let versions = if versioning {
            an.loops
                .iter()
                .enumerate()
                .map(|(plan, lp)| {
                    let n = lp.last + 1 - lp.header;
                    Version {
                        plan,
                        header: lp.header,
                        entry: lp.entry,
                        last: lp.last,
                        pre: b.create_block(),
                        to_b: b.create_block(),
                        test: b.create_block(),
                        to_b_test: b.create_block(),
                        a: (0..n).map(|_| b.create_block()).collect(),
                        b: (0..n).map(|_| b.create_block()).collect(),
                    }
                })
                .collect()
        } else {
            Vec::new()
        };
        let exit_blk = b.create_block();
        let fail_blk = b.create_block();
        b.set_cold_block(exit_blk);
        b.set_cold_block(fail_blk);
        // Placeholders until the entry block defines them.
        let entry = b.create_block();
        b.append_block_params_for_function_params(entry);
        b.switch_to_block(entry);
        let p = b.block_params(entry).to_vec();
        // Zeros of every machine type, for `keep_params` (constants are
        // rematerialized where used).
        let zeros = [types::I8, types::I64, types::F32, types::F64].map(|t| (t, zero(b, t)));
        let dirty_cut = an
            .blocks
            .iter()
            .enumerate()
            .map(|(bi, blk)| {
                let mut n = 0;
                for r in 0..an.nregs {
                    if matches!(an.entry[bi][r], Ab::Reg(_)) && an.live(blk.start, r) {
                        n += 1;
                        if n == MAX_DIRTY {
                            return r + 1;
                        }
                    }
                }
                an.nregs
            })
            .collect();
        Self {
            b,
            module,
            f,
            fidx,
            an,
            h,
            self_ref,
            host_cc,
            ret: Class::of(&f.ret),
            vars: HashMap::new(),
            fuel,
            ctxv: p[0],
            basev: p[1],
            depthv: p[3],
            retpv: has_retp(f).then(|| p[5]),
            st: RegStates::new(vec![MEM; an.nregs]),
            blocks,
            exit_blk,
            fail_blk,
            sigs: HashMap::new(),
            raw_fuel: None,
            dead: false,
            pc: 0,
            lay,
            dirty_cut,
            exit_stub: None,
            cold: None,
            anchored: HashSet::new(),
            recomputed: 0,
            slow_carry: HashMap::new(),
            facts: Facts::default(),
            gens: vec![0; an.nregs],
            nvars: 1,
            after_interp: None,
            over: false,
            fact_hits: 0,
            map_helpers: 0,
            alloc_helpers: 0,
            move_helpers: 0,
            zeros,
            versions,
            copy: None,
            base: Facts::default(),
            incoming: HashMap::new(),
            recording: true,
            covered_store: false,
            base_lost: false,
            facts_carried: 0,
            stack_check: false,
            checked_at: None,
        }
    }

    /// Whether the function under construction is over a size limit of
    /// one compile (IR instructions, SSA values, `variables × blocks`).
    /// Checked at every guard and every instruction, so the work and
    /// memory spent on a function that ends up refused stay bounded by
    /// those limits (plus one instruction's worth).
    fn over_limit(&mut self) -> bool {
        let dfg = &self.b.func.dfg;
        if dfg.num_insts() > MAX_IR
            || dfg.num_values() > MAX_VALUES
            || self.nvars.saturating_mul(dfg.num_blocks()) > MAX_VAR_BLOCKS
        {
            self.over = true;
        }
        self.over
    }

    // ---- small builders ----

    fn i64c(&mut self, v: i64) -> ir::Value {
        self.b.ins().iconst(types::I64, v)
    }

    fn var(&mut self, r: usize, k: Class) -> Vec<Variable> {
        if let Some(v) = self.vars.get(&(r, k)) {
            return v.clone();
        }
        let v: Vec<Variable> = class_types(k)
            .iter()
            .map(|t| self.b.declare_var(*t))
            .collect();
        self.nvars += v.len();
        self.vars.insert((r, k), v.clone());
        v
    }

    fn read_var(&mut self, r: usize, k: Class) -> Vec<ir::Value> {
        if let Some(c) = &self.cold
            && let Some((_, _, v)) = c.regs.iter().find(|x| x.0 == r && x.1 == k)
        {
            return v.clone();
        }
        self.var(r, k)
            .into_iter()
            .map(|v| self.b.use_var(v))
            .collect()
    }

    fn slot_off(r: usize) -> i32 {
        r as i32 * SLOT
    }

    fn load_tag(&mut self, p: ir::Value, off: i32) -> ir::Value {
        self.b.ins().load(types::I8, flags(), p, off)
    }

    fn sig(&mut self, name: &'static str, params: &[ir::Type], rets: &[ir::Type]) -> ir::SigRef {
        if let Some(s) = self.sigs.get(name) {
            // One name, one shape (a reused name would call a helper with
            // the wrong arguments).
            debug_assert!(
                self.b.func.dfg.signatures[*s].params.len() == params.len()
                    && self.b.func.dfg.signatures[*s].returns.len() == rets.len(),
                "helper signature `{name}` reused with another shape"
            );
            return *s;
        }
        // Helpers are Rust `extern "C"` functions: the host convention.
        let mut s = Signature::new(self.host_cc);
        for p in params {
            s.params.push(AbiParam::new(*p));
        }
        for r in rets {
            s.returns.push(AbiParam::new(*r));
        }
        let sr = self.b.import_signature(s);
        self.sigs.insert(name, sr);
        sr
    }

    /// Switches to `blk`, ending every guard fact: a block other than a
    /// guard's continuation may be reached on paths the facts were not
    /// established on.
    fn switch_to(&mut self, blk: ir::Block) {
        self.facts = Facts::default();
        self.cold = None;
        self.anchored.clear();
        self.b.switch_to_block(blk);
    }

    /// Switches to `blk`, a block whose only predecessor is the current
    /// cold block, keeping the values it received ([`Cold`]).
    fn switch_in_cold(&mut self, blk: ir::Block) {
        self.facts = Facts::default();
        self.anchored.clear();
        self.b.switch_to_block(blk);
    }

    /// Switches to `blk`, a block dominated by the current one whose only
    /// other predecessors (if any) are cold blocks that end in a side
    /// exit or rejoin without changing any container (a dropped register
    /// value, a closed write-back sequence), keeping the guard facts
    /// `keep`.
    fn continue_in(&mut self, blk: ir::Block, keep: Facts) {
        self.b.switch_to_block(blk);
        self.cold = None;
        self.facts = keep;
    }

    /// Calls helper at `addr` with signature `sig`. Helpers may change
    /// anything in memory: every guard fact ends.
    fn call_helper(&mut self, sig: ir::SigRef, addr: usize, args: &[ir::Value]) -> Vec<ir::Value> {
        self.facts = Facts::default();
        self.call_pure(sig, addr, args)
    }

    /// Calls a pure function (a math builtin) at `addr`: it touches no
    /// memory, so the guard facts stay.
    fn call_pure(&mut self, sig: ir::SigRef, addr: usize, args: &[ir::Value]) -> Vec<ir::Value> {
        let a = self.i64c(addr as i64);
        let inst = self.b.ins().call_indirect(sig, a, args);
        self.b.inst_results(inst).to_vec()
    }

    fn ret_zeros(&mut self) -> Vec<ir::Value> {
        let mut out = vec![self.i64c(-1)];
        if let Some(k) = self.ret {
            for t in class_types(k) {
                let z = zero(self.b, *t);
                out.push(z);
            }
        }
        out
    }

    // ---- register state ----

    /// Stores cached register `r` to memory (without changing the state).
    fn store_reg(&mut self, r: usize) {
        if let Some(k) = self.st[r].k {
            let vals = self.read_var(r, k);
            let base = self.basev;
            store_value(self.b, k, &vals, base, Self::slot_off(r));
        }
    }

    /// Writes register `r` back if it is dirty.
    fn flush(&mut self, r: usize) {
        if self.st[r].k.is_some() && self.st[r].dirty {
            self.store_reg(r);
            self.st.set_dirty(r, false);
        }
    }

    /// The live dirty registers before `pc` (what a side exit there
    /// writes back), with their classes, in register order.
    fn exit_regs(&self, pc: usize) -> Vec<(usize, Class)> {
        self.st
            .dirty_regs()
            .filter(|&r| self.an.live(pc, r))
            .filter_map(|r| self.st[r].k.map(|k| (r, k)))
            .collect()
    }

    /// Bounds what a side exit before `pc` writes back: past
    /// [`MAX_DIRTY`] live dirty registers, the highest are written back
    /// here, in the current (hot) block.
    fn limit_dirty(&mut self, pc: usize) {
        let regs = self.exit_regs(pc);
        for &(r, _) in regs.iter().skip(MAX_DIRTY) {
            self.flush(r);
        }
    }

    /// The fuel variable's current value.
    fn fuel_val(&mut self) -> ir::Value {
        self.b.use_var(self.fuel)
    }

    /// Defines the fuel variable.
    fn set_fuel(&mut self, v: ir::Value) {
        self.b.def_var(self.fuel, v);
    }

    /// Defines register `r`'s variables (class `k`) as `vals`.
    fn def_vars(&mut self, r: usize, k: Class, vals: &[ir::Value]) {
        let vars = self.var(r, k);
        for (v, x) in vars.iter().zip(vals) {
            self.b.def_var(*v, *x);
        }
        self.forget_cold(r);
    }

    /// Register `r` was redefined: a cold block's copy is stale.
    fn forget_cold(&mut self, r: usize) {
        if let Some(c) = &mut self.cold {
            c.regs.retain(|x| x.0 != r);
        }
    }

    /// The registers among `regs` whose values a cold block must receive
    /// as block arguments rather than recompute: those whose pure
    /// expression, back to values the hot path has computed (instruction
    /// results with effects, block parameters, [`Self::anchored`] values),
    /// is too large to recompute in one more cold block
    /// ([`MAX_RECOMPUTE`], and the function's budget). Cranelift places a pure value where it is first
    /// used, so the others are recomputed in the cold block, at a bounded
    /// cost.
    fn anchor_regs(&mut self, regs: &[(usize, Class)]) -> Vec<(usize, Class)> {
        let mut out = Vec::new();
        for &(r, k) in regs {
            let vals = self.read_var(r, k);
            let mut size = 0;
            let mut big = false;
            for &v in &vals {
                let n = self.recompute_size(v);
                big |= n > MAX_RECOMPUTE;
                size += n;
            }
            let budget = self.b.func.dfg.num_insts();
            if big || self.recomputed + size > budget {
                out.push((r, k));
            } else {
                self.recomputed += size;
            }
        }
        out
    }

    /// The cost of recomputing `v` in a cold block, counted up to about
    /// `MAX_RECOMPUTE + 1`: the pure instructions computing it back to
    /// values the hot path has computed, plus those values (the leaves:
    /// results with effects such as loads, block parameters) that are not
    /// anchored, since each must stay live (in a register or a spill
    /// slot) from its definition to the cold block.
    fn recompute_size(&self, v: ir::Value) -> usize {
        let dfg = &self.b.func.dfg;
        // `seen`: the pure instructions and the leaves reached.
        let mut seen = HashSet::new();
        let root = dfg.resolve_aliases(v);
        let mut stack = vec![root];
        while let Some(x) = stack.pop() {
            let x = dfg.resolve_aliases(x);
            if self.anchored.contains(&x) || !seen.insert(x) {
                continue;
            }
            let pure = match dfg.value_def(x) {
                ir::ValueDef::Result(inst, _) => pure_inst(dfg, inst).then_some(inst),
                _ => None,
            };
            let Some(inst) = pure else {
                if x == root {
                    // Passing a computed value costs nothing extra.
                    seen.remove(&x);
                }
                continue;
            };
            if seen.len() > MAX_RECOMPUTE {
                break;
            }
            stack.extend(dfg.inst_values(inst));
        }
        seen.len()
    }

    /// Records that the values of `regs` (and the expressions computing
    /// them) are computed in the hot path from here on: they are passed
    /// on a branch in the current, hot block.
    fn mark_anchored(&mut self, regs: &[(usize, Class)]) {
        let mut stack = Vec::new();
        for &(r, k) in regs {
            stack.extend(self.read_var(r, k));
        }
        while let Some(x) = stack.pop() {
            let x = self.b.func.dfg.resolve_aliases(x);
            if !self.anchored.insert(x) {
                continue;
            }
            let dfg = &self.b.func.dfg;
            if let ir::ValueDef::Result(inst, _) = dfg.value_def(x)
                && pure_inst(dfg, inst)
            {
                stack.extend(dfg.inst_values(inst));
            }
        }
    }

    /// Appends parameters for the values of `regs` to `blk`; returns the
    /// branch arguments that pass them from the current block.
    fn carry_params(&mut self, blk: ir::Block, regs: &[(usize, Class)]) -> Vec<BlockArg> {
        self.mark_anchored(regs);
        let mut args = Vec::new();
        for &(r, k) in regs {
            for (v, t) in self.read_var(r, k).into_iter().zip(class_types(k)) {
                self.b.append_block_param(blk, *t);
                args.push(BlockArg::from(v));
            }
        }
        args
    }

    /// Enters cold block `blk` (the builder is in it) whose parameters
    /// from `first` on hold the values of `regs` (see
    /// [`Self::carry_params`]): they are kept ([`Self::keep_params`]) and
    /// read in place of the registers' variables ([`Cold`]).
    fn enter_cold(&mut self, blk: ir::Block, first: usize, regs: &[(usize, Class)]) {
        let p = self.b.block_params(blk)[first..].to_vec();
        if p.is_empty() {
            return;
        }
        self.keep_params(blk, first);
        let mut i = 0;
        let mut cold = Cold::default();
        for &(r, k) in regs {
            let n = class_types(k).len();
            cold.regs.push((r, k, p[i..i + n].to_vec()));
            i += n;
        }
        self.cold = Some(cold);
    }

    /// Keeps the parameters of `blk` (the current, just entered, block)
    /// from `first` on: Cranelift removes a block parameter that receives
    /// a single value (`remove_constant_phis`), which is every parameter
    /// of a block with one predecessor, and would then place the values in
    /// the cold block after all (see [`Cold`]). A branch that is never
    /// taken (on `ctx.zero`, always 0, a load the compiler cannot fold)
    /// to a block that passes zeros back gives each parameter a second,
    /// different value. Continues in a new block (in the same cold
    /// region).
    fn keep_params(&mut self, blk: ir::Block, first: usize) {
        let tys: Vec<ir::Type> = self.b.block_params(blk)[first..]
            .iter()
            .map(|v| self.b.func.dfg.value_type(*v))
            .collect();
        let head: Vec<ir::Value> = self.b.block_params(blk)[..first].to_vec();
        let z = self.b.ins().load(types::I8, flags(), self.ctxv, OFF_ZERO);
        let back = self.b.create_block();
        self.b.set_cold_block(back);
        let body = self.b.create_block();
        self.b.set_cold_block(body);
        self.b.ins().brif(z, back, NOARGS, body, NOARGS);
        self.b.switch_to_block(back);
        let mut args: Vec<BlockArg> = head.into_iter().map(BlockArg::from).collect();
        for t in tys {
            let v = match self.zeros.iter().find(|z| z.0 == t) {
                Some(z) => z.1,
                None => zero(self.b, t),
            };
            args.push(BlockArg::from(v));
        }
        self.b.ins().jump(blk, &args);
        self.b.switch_to_block(body);
    }

    /// Branches to a new cold block if `cond` is true, passing it `extra`
    /// and the values of `regs` (see [`Cold`]), and continues there;
    /// returns the cold block's copies of `extra`, the continuation
    /// block (for the caller to switch to) and the hot path's
    /// [`Self::anchored`] values there.
    fn brif_cold(
        &mut self,
        cond: ir::Value,
        regs: &[(usize, Class)],
        extra: &[ir::Value],
    ) -> (Vec<ir::Value>, ir::Block, HashSet<ir::Value>) {
        let blk = self.b.create_block();
        self.b.set_cold_block(blk);
        let mut args: Vec<BlockArg> = Vec::new();
        for &x in extra {
            let t = self.b.func.dfg.value_type(x);
            self.b.append_block_param(blk, t);
            args.push(BlockArg::from(x));
        }
        args.extend(self.carry_params(blk, regs));
        let cont = self.b.create_block();
        self.b.ins().brif(cond, blk, &args, cont, NOARGS);
        let anchored = std::mem::take(&mut self.anchored);
        self.switch_to(blk);
        let ex = self.b.block_params(blk)[..extra.len()].to_vec();
        self.enter_cold(blk, extra.len(), regs);
        (ex, cont, anchored)
    }

    /// The registers whose values a cold path before `pc` (an instruction
    /// with effect `e`) may read: the live dirty ones (what a side exit
    /// writes back) and the instruction's operands.
    fn cold_regs(&self, pc: usize, e: &analysis::Effect) -> Vec<(usize, Class)> {
        let mut regs = Vec::new();
        for r in 0..self.an.nregs {
            let Some(k) = self.st[r].k else { continue };
            let used = e.uses.iter().any(|&(u, _)| usize::from(u) == r);
            if used || (self.st[r].dirty && self.an.live(pc, r)) {
                regs.push((r, k));
            }
        }
        regs
    }

    /// A new slow-path block for the instruction at `pc` with effect `e`:
    /// every branch to it ([`Fail::Slow`]) passes the values of the
    /// registers the slow path may read ([`Self::cold_regs`]);
    /// [`Self::enter_slow`] switches to it.
    fn slow_block(&mut self, pc: usize, e: &analysis::Effect) -> ir::Block {
        let all = self.cold_regs(pc, e);
        let regs = self.anchor_regs(&all);
        let blk = self.b.create_block();
        self.b.set_cold_block(blk);
        for &(_, k) in &regs {
            for t in class_types(k) {
                self.b.append_block_param(blk, *t);
            }
        }
        self.slow_carry.insert(blk, regs);
        blk
    }

    /// Switches to a block from [`Self::slow_block`].
    fn enter_slow(&mut self, blk: ir::Block) {
        self.switch_to(blk);
        if let Some(regs) = self.slow_carry.get(&blk).cloned() {
            self.enter_cold(blk, 0, &regs);
        }
    }

    /// Jumps from the current block to the side exit before `pc`: the
    /// stub shared by every exit writing back the same registers (the
    /// live dirty ones; [`Self::limit_dirty`] must have bounded them),
    /// passing the pc, the fuel to report and the register values (a stub
    /// has many predecessors passing different values, so its parameters
    /// stay). Ends the current block; the builder is left in a new stub,
    /// if one was made.
    fn jump_exit(&mut self, pc: usize) {
        let regs = self.exit_regs(pc);
        debug_assert!(regs.len() <= MAX_DIRTY, "unbounded side exit");
        let fuel = match self.raw_fuel {
            Some(v) => v,
            None => {
                let f = self.fuel_val();
                let extra = i64::from(self.an.charged_after.get(pc).copied().unwrap_or(0));
                self.b.ins().iadd_imm_s(f, extra)
            }
        };
        let pcv = self.i64c(pc as i64);
        let mut vals = Vec::new();
        let mut tys = Vec::new();
        for &(r, k) in &regs {
            vals.extend(self.read_var(r, k));
            tys.extend_from_slice(class_types(k));
        }
        let mut args = vec![BlockArg::from(pcv), BlockArg::from(fuel)];
        args.extend(vals.iter().map(|v| BlockArg::from(*v)));
        if let Some((key, d)) = &self.exit_stub
            && *key == regs
        {
            let d = *d;
            self.b.ins().jump(d, &args);
            return;
        }
        let d = self.b.create_block();
        self.b.set_cold_block(d);
        self.b.append_block_param(d, types::I64);
        self.b.append_block_param(d, types::I64);
        for t in &tys {
            self.b.append_block_param(d, *t);
        }
        self.exit_stub = Some((regs.clone(), d));
        self.b.ins().jump(d, &args);
        self.switch_to(d);
        let p = self.b.block_params(d).to_vec();
        let mut i = 2;
        for &(r, k) in &regs {
            let n = class_types(k).len();
            let base = self.basev;
            store_value(self.b, k, &p[i..i + n], base, Self::slot_off(r));
            i += n;
        }
        let ex = self.exit_blk;
        self.b
            .ins()
            .jump(ex, &[BlockArg::from(p[0]), BlockArg::from(p[1])]);
    }

    /// Leaves machine code before `pc` if `fail` is true.
    fn guard(&mut self, fail: ir::Value, pc: usize) {
        self.check(fail, Fail::Exit(pc));
    }

    /// The one function that emits guards: if `fail` is true, leaves
    /// machine code before an instruction or takes a slow path; otherwise
    /// continues in a fresh block dominated by the current one.
    fn check(&mut self, fail: ir::Value, on: Fail) {
        self.over_limit();
        match on {
            Fail::Exit(pc) => self.exit_if(fail, pc, None),
            Fail::After(pc) => {
                // The helper charged `pc`; what the segment charged
                // beyond it is returned (0 if `pc` ended the segment,
                // so `pc + 1` may start one: nothing charged for it).
                let f = self.fuel_val();
                let rest = i64::from(self.an.charged_after[pc]) - 1;
                let f = self.b.ins().iadd_imm_s(f, rest);
                let saved = self.raw_fuel.replace(f);
                self.exit_if(fail, pc + 1, None);
                self.raw_fuel = saved;
            }
            Fail::Slow(slow) => {
                let keep = self.facts.clone();
                let regs = self.slow_carry.get(&slow).cloned().unwrap_or_default();
                self.mark_anchored(&regs);
                let mut args: Vec<BlockArg> = Vec::new();
                for &(r, k) in &regs {
                    args.extend(self.read_var(r, k).into_iter().map(BlockArg::from));
                }
                let c = self.b.create_block();
                self.b.ins().brif(fail, slow, &args, c, NOARGS);
                self.b.seal_block(c);
                self.continue_in(c, keep);
            }
        }
    }

    /// Leaves machine code before `pc` if `fail` is true, through a cold
    /// block that receives the values the exit writes back (see [`Cold`]),
    /// flags the exit as soft if `why` (a `ctx::SOFT_*` reason) is given
    /// (so that it does not count towards abandoning the function), makes
    /// the pc and the fuel adjustment (constants: only on the taken edge)
    /// and branches to the shared stub.
    fn exit_if(&mut self, fail: ir::Value, pc: usize, why: Option<u8>) {
        let keep = self.facts.clone();
        self.limit_dirty(pc);
        let all = self.exit_regs(pc);
        let regs = self.anchor_regs(&all);
        let (_, c, anchored) = self.brif_cold(fail, &regs, &[]);
        if let Some(why) = why {
            let w = self.b.ins().iconst(types::I8, i64::from(why));
            let ctxv = self.ctxv;
            self.b.ins().store(flags(), w, ctxv, OFF_EXIT_SOFT);
        }
        self.jump_exit(pc);
        // The continuation's only predecessor is known: sealed now, the
        // SSA builder resolves variables there at once, and
        // `recompute_size` sees real values rather than placeholders.
        self.b.seal_block(c);
        self.continue_in(c, keep);
        self.anchored = anchored;
    }

    /// [`Self::guard`] for a soft exit (`why`: a `ctx::SOFT_*` reason).
    fn guard_soft(&mut self, fail: ir::Value, pc: usize, why: u8) {
        self.over_limit();
        self.exit_if(fail, pc, Some(why));
    }

    /// Always leaves machine code before `pc` (an instruction that would
    /// fault, or whose operands are of a class it cannot be compiled
    /// for); the rest of the block is unreachable.
    fn force_deopt(&mut self, pc: usize) {
        self.limit_dirty(pc);
        self.jump_exit(pc);
        self.dead = true;
    }

    /// The plain value of register `r` as class `k`, loading (and
    /// tag-checking) it from memory if needed; `None` if it is cached as
    /// another class.
    fn get(&mut self, r: usize, k: Class) -> Option<Vec<ir::Value>> {
        match self.st[r].k {
            Some(c) if c == k => Some(self.read_var(r, k)),
            Some(_) => None,
            None => {
                let base = self.basev;
                let off = Self::slot_off(r);
                let tag = self.load_tag(base, off);
                let bad = self
                    .b
                    .ins()
                    .icmp_imm_s(IntCC::NotEqual, tag, i64::from(class_tag(k)));
                let pc = self.pc;
                self.guard(bad, pc);
                let vars = self.var(r, k);
                let mut out = Vec::new();
                for (i, (v, t)) in vars.iter().zip(class_types(k)).enumerate() {
                    let x = self
                        .b
                        .ins()
                        .load(*t, flags(), base, off + comp_offset(k, i));
                    self.b.def_var(*v, x);
                    out.push(x);
                }
                self.forget_cold(r);
                self.st.set(
                    r,
                    Rs {
                        k: Some(k),
                        dirty: false,
                        heap: false,
                    },
                );
                Some(out)
            }
        }
    }

    /// Drops a heap value in the slot at `p + off`, if there is one. With
    /// `keep`, the guard facts survive: the caller has already ended those
    /// about the slot's value (`Tr::bump`), and dropping one value cannot
    /// free or change a container another fact's register or global
    /// still holds.
    fn drop_check_at(&mut self, p: ir::Value, off: i32, keep: bool) {
        let facts = keep.then(|| self.facts.clone());
        let anchored = std::mem::take(&mut self.anchored);
        let tag = self.load_tag(p, off);
        let heap = self.b.ins().icmp_imm_s(
            IntCC::UnsignedGreaterThanOrEqual,
            tag,
            i64::from(TAG_FIRST_HEAP),
        );
        let d = self.b.create_block();
        self.b.set_cold_block(d);
        let c = self.b.create_block();
        self.b.ins().brif(heap, d, NOARGS, c, NOARGS);
        self.switch_to(d);
        let slot = self.b.ins().iadd_imm_s(p, i64::from(off));
        let sig = self.sig("drop", &[types::I64, types::I64], &[types::I64]);
        let ctxv = self.ctxv;
        let r = self.call_helper(sig, self.h.drop_slot, &[ctxv, slot])[0];
        // -1: the helper caught a panic; leave at once (`fail_blk`).
        let neg = self.b.ins().icmp_imm_s(IntCC::SignedLessThan, r, 0);
        let fl = self.fail_blk;
        self.b.ins().brif(neg, fl, NOARGS, c, NOARGS);
        // Both predecessors are known: sealed, so that variables read
        // after it resolve to real values (see `recompute_size`).
        self.b.seal_block(c);
        match facts {
            Some(f) => {
                self.continue_in(c, f);
                self.anchored = anchored;
            }
            None => self.switch_to(c),
        }
    }

    /// Leaves machine code before `pc` (softly) if one of the dead
    /// registers `regs` holds a heap value: the target block's state says
    /// they hold none (see `analysis::forward`), and machine code may not
    /// drop them itself, because the interpreter drops a value exactly
    /// when it overwrites the register, and dropping it earlier could
    /// spare a later copy on write, which is metered. Their tags are or-ed
    /// together and tested at once: a valid tag is below 16, and the heap
    /// tags are exactly those with bit 3 set.
    fn require_clean(&mut self, regs: &[usize], pc: usize) {
        if regs.is_empty() {
            return;
        }
        let heap = self.heap_tags(regs);
        self.guard_soft(heap, pc, ctx::SOFT_LIMIT);
    }

    /// Drops the heap values that the dead registers `regs` (not empty)
    /// may hold, on an edge into a block that expects none, where the
    /// interpreter would drop them later with no difference it could
    /// tell (`analysis::early_drops`). One test on the hot path; the guard
    /// facts survive (the values are dead: no fact is about them, and
    /// dropping one cannot free a container a fact's register or global
    /// still holds).
    fn drop_stale(&mut self, regs: &[usize]) {
        let facts = self.facts.clone();
        let anchored = std::mem::take(&mut self.anchored);
        let heap = self.heap_tags(regs);
        let d = self.b.create_block();
        self.b.set_cold_block(d);
        let c = self.b.create_block();
        self.b.ins().brif(heap, d, NOARGS, c, NOARGS);
        self.switch_to(d);
        let base = self.basev;
        for &r in regs {
            self.drop_check_at(base, Self::slot_off(r), false);
        }
        self.b.ins().jump(c, NOARGS);
        self.b.seal_block(c);
        self.continue_in(c, facts);
        self.anchored = anchored;
    }

    /// Non-zero if one of the slots of `regs` (not empty) holds a heap
    /// value: their tags are or-ed together and tested at once (a valid
    /// tag is below 16, and the heap tags are exactly those with bit 3
    /// set).
    fn heap_tags(&mut self, regs: &[usize]) -> ir::Value {
        const _: () = assert!(TAG_FIRST_HEAP == 8 && ctx::TAG_LAST < 16);
        let base = self.basev;
        let mut acc: Option<ir::Value> = None;
        for &r in regs {
            let t = self.load_tag(base, Self::slot_off(r));
            acc = Some(match acc {
                Some(a) => self.b.ins().bor(a, t),
                None => t,
            });
        }
        let acc = acc.unwrap_or_else(|| self.b.ins().iconst(types::I8, 0));
        self.b.ins().band_imm_s(acc, i64::from(TAG_FIRST_HEAP))
    }

    /// Defines register `r` as a plain value computed by machine code.
    fn def(&mut self, r: usize, k: Class, vals: &[ir::Value]) {
        self.bump(r);
        if self.st[r].heap {
            let base = self.basev;
            self.drop_check_at(base, Self::slot_off(r), true);
        }
        self.def_vars(r, k, vals);
        self.st.set(
            r,
            Rs {
                k: Some(k),
                dirty: true,
                heap: false,
            },
        );
    }

    /// Register `r` was written in memory by a helper or callee.
    fn def_mem(&mut self, r: usize) {
        self.bump(r);
        self.st.set(r, MEM);
    }

    /// Register `r` gets a new value: facts keyed on its old one end.
    fn bump(&mut self, r: usize) {
        self.forget_cold(r);
        if let Some(g) = self.gens.get_mut(r) {
            *g = g.wrapping_add(1);
            let gen_now = *g;
            let stale = |k: &ArrKey| matches!(*k, ArrKey::Reg(x, gn) if x == r && gn != gen_now);
            let stale_e = |k: &ElemKey| match *k {
                ElemKey::Index(a, i, gi) => stale(&a) || (i == r && gi != gen_now),
                ElemKey::Reg(x, gn) => x == r && gn != gen_now,
            };
            self.facts.arrs.retain(|f| !stale(&f.key));
            self.facts.elems.retain(|f| !stale_e(&f.key));
            self.facts.fields.retain(|f| !stale_e(&f.key));
            self.facts
                .ranges
                .retain(|f| !stale(&f.arr) && !(f.idx == r && f.idx_gen != gen_now));
        }
    }

    // ---- control flow ----

    /// The block to branch to for the edge to `target_pc`: the target
    /// itself if no reconciliation is needed, else a fresh block queued in
    /// `pending`.
    fn edge(&mut self, target_pc: usize, pending: &mut Vec<Pending>) -> R<ir::Block> {
        let bi = self.an.block_of[target_pc];
        let target = self.target_of(bi);
        self.record_edge(target);
        if self.needs_reconcile(bi)? {
            let blk = self.b.create_block();
            pending.push(Pending { blk, target_pc });
            Ok(blk)
        } else {
            Ok(target)
        }
    }

    /// Whether register `r`, cached at the entry of block `bi`, must be
    /// clean there: past the block's dirty cut.
    fn must_be_clean(&self, bi: usize, r: usize) -> bool {
        r >= self.dirty_cut[bi]
    }

    fn needs_reconcile(&self, bi: usize) -> R<bool> {
        let start = self.an.blocks[bi].start;
        let state = self.entry_state(bi);
        for r in 0..self.an.nregs {
            let s = self.st[r];
            let live = self.an.live(start, r);
            match state[r] {
                Ab::Reg(k) => match s.k {
                    Some(c) if c == k => {
                        if s.dirty && self.must_be_clean(bi, r) {
                            return Ok(true);
                        }
                    }
                    Some(_) => return Err(format!("register {r} class mismatch at {start}")),
                    None => return Ok(true),
                },
                Ab::Mem => {
                    if s.k.is_some() && s.dirty && live {
                        return Ok(true);
                    }
                }
                Ab::Plain => {
                    if s.heap {
                        return Ok(true);
                    }
                }
                Ab::Unset => return Err(format!("edge into unanalyzed block at {start}")),
            }
        }
        Ok(false)
    }

    /// Emits reconciliation code for the edge to `target_pc` in the
    /// current block and jumps there. Leaves `st` unchanged.
    fn reconcile_and_jump(&mut self, target_pc: usize) -> R<()> {
        let bi = self.an.block_of[target_pc];
        let start = self.an.blocks[bi].start;
        let state = self.entry_state(bi);
        let target = self.target_of(bi);
        let saved = self.st.clone();
        let saved_raw = self.raw_fuel;
        let mut clean = Vec::new();
        for r in 0..self.an.nregs {
            let live = self.an.live(start, r);
            match state[r] {
                Ab::Reg(k) => {
                    if self.must_be_clean(bi, r) {
                        // Clean on entry (see `dirty_cut`).
                        self.flush(r);
                    }
                    if self.st[r].k.is_none() {
                        // Live in memory here, cached at the target: load
                        // it; a mismatch leaves before the target (its
                        // segment is not charged yet).
                        let f = self.fuel_val();
                        self.raw_fuel = Some(f);
                        let pc = self.pc;
                        self.pc = target_pc;
                        let got = self.get(r, k);
                        self.pc = pc;
                        self.raw_fuel = saved_raw;
                        if got.is_none() {
                            return Err("unexpected class".to_string());
                        }
                    }
                }
                Ab::Mem => {
                    if live {
                        self.flush(r);
                    }
                }
                Ab::Plain => {
                    if self.st[r].heap {
                        clean.push(r);
                        self.st.set_heap(r, false);
                    }
                }
                Ab::Unset => return Err("edge into unanalyzed block".to_string()),
            }
        }
        // Stale heap values the interpreter would drop later, at no
        // difference it could tell: dropped here.
        let (drops, clean): (Vec<usize>, Vec<usize>) = clean
            .into_iter()
            .partition(|&r| self.an.drop_ok.get(bi).is_some_and(|b| b.get(r)));
        if !drops.is_empty() {
            self.drop_stale(&drops);
        }
        let to_b = self.versions.iter().find_map(|v| {
            if v.pre == target {
                Some(v.to_b)
            } else if v.test == target && v.entry != v.header {
                Some(v.to_b_test)
            } else {
                None
            }
        });
        match (clean.is_empty(), to_b) {
            (true, _) => {}
            (false, Some(to_b)) => {
                // Into a versioned loop: a stale heap value in a register
                // the loop writes as a plain value selects the plain
                // copy, whose writes drop it at the same instruction as
                // the interpreter (see "Loop versions").
                let heap = self.heap_tags(&clean);
                self.b.ins().brif(heap, to_b, NOARGS, target, NOARGS);
                self.st = saved;
                return Ok(());
            }
            (false, None) => {
                // Not charged yet: leaves with the fuel as it is.
                let f = self.fuel_val();
                self.raw_fuel = Some(f);
                self.require_clean(&clean, target_pc);
                self.raw_fuel = saved_raw;
            }
        }
        self.b.ins().jump(target, NOARGS);
        self.st = saved;
        Ok(())
    }

    fn fill_pending(&mut self, pending: Vec<Pending>) -> R<()> {
        let rec = std::mem::replace(&mut self.recording, false);
        for p in pending {
            self.switch_to(p.blk);
            self.reconcile_and_jump(p.target_pc)?;
        }
        self.recording = rec;
        Ok(())
    }

    /// Ends the block with a conditional branch: to `taken` if `cond`,
    /// else to `fall`.
    fn branch(&mut self, cond: ir::Value, taken: usize, fall: usize) -> R<()> {
        let mut pending = Vec::new();
        let bt = self.edge(taken, &mut pending)?;
        let bf = self.edge(fall, &mut pending)?;
        if bt == bf {
            self.b.ins().jump(bt, NOARGS);
        } else {
            self.b.ins().brif(cond, bt, NOARGS, bf, NOARGS);
        }
        self.fill_pending(pending)?;
        self.dead = true;
        Ok(())
    }

    fn jump_to(&mut self, target: usize) -> R<()> {
        let t = self.target_of(self.an.block_of[target]);
        self.record_edge(t);
        self.reconcile_and_jump(target)?;
        self.dead = true;
        Ok(())
    }

    // ---- function structure ----

    #[allow(clippy::too_many_lines)]
    fn build(&mut self) -> R<()> {
        let entry = self.b.current_block().ok_or("no entry block")?;
        let params = self.b.block_params(entry).to_vec();
        let fuelp = params[2];
        let entryp = params[4];
        self.set_fuel(fuelp);

        // Shared exits.
        {
            let ex = self.exit_blk;
            let pcp = self.b.append_block_param(ex, types::I64);
            let fp = self.b.append_block_param(ex, types::I64);
            let fl = self.fail_blk;
            let normal = self.b.create_block();
            let dispatch = self.b.create_block();
            let isz = self.b.ins().icmp_imm_s(IntCC::Equal, entryp, 0);
            self.b.ins().brif(isz, normal, NOARGS, dispatch, NOARGS);

            self.switch_to(ex);
            let ctxv = self.ctxv;
            let pc32 = self.b.ins().ireduce(types::I32, pcp);
            self.b.ins().store(flags(), pc32, ctxv, OFF_EXIT_PC);
            let kind = self.b.ins().iconst(types::I32, i64::from(ctx::EXIT_DEOPT));
            self.b.ins().store(flags(), kind, ctxv, OFF_EXIT_KIND);
            let base = self.basev;
            self.b.ins().store(flags(), base, ctxv, OFF_EXIT_BASE);
            self.b.ins().store(flags(), fp, ctxv, OFF_EXIT_FUEL);
            let fi = self.b.ins().iconst(types::I32, self.fidx as i64);
            self.b.ins().store(flags(), fi, ctxv, OFF_EXIT_FUNC);
            let z = self.ret_zeros();
            self.b.ins().return_(&z);

            self.switch_to(fl);
            let z = self.ret_zeros();
            self.b.ins().return_(&z);

            // Native call entry: start with the plain parameters in
            // variables. The caller's depth budget covers this frame's
            // native stack if it fits in `stack::FRAME_UNIT` or makes no
            // calls (see `jit::enter`); a larger one checks that the
            // budget's levels still fit above the floor below it.
            self.switch_to(normal);
            let low = if self.stack_check {
                let sp = self.b.ins().get_stack_pointer(types::I64);
                let floor = self
                    .b
                    .ins()
                    .load(types::I64, flags(), ctxv, OFF_STACK_FLOOR);
                let depth = self.depthv;
                let units = self
                    .b
                    .ins()
                    .ishl_imm_s(depth, i64::from(super::stack::LOG_FRAME_UNIT));
                let need = self.b.ins().iadd(floor, units);
                Some(self.b.ins().icmp(IntCC::UnsignedLessThan, sp, need))
            } else {
                None
            };
            self.st = RegStates::new(vec![MEM; self.an.nregs]);
            let mut i = fixed_params(self.f);
            for (r, ty) in self.f.params.iter().enumerate() {
                if let Some(k) = Class::of(ty) {
                    let n = k.width();
                    let vals = params[i..i + n].to_vec();
                    i += n;
                    let vars = self.var(r, k);
                    for (v, x) in vars.iter().zip(&vals) {
                        self.b.def_var(*v, *x);
                    }
                    self.st.set(
                        r,
                        Rs {
                            k: Some(k),
                            dirty: true,
                            heap: false,
                        },
                    );
                }
            }
            if let Some(low) = low {
                self.raw_fuel = Some(fuelp);
                self.pc = 0;
                self.guard_soft(low, 0, ctx::SOFT_LIMIT);
                self.raw_fuel = None;
            }
            self.reconcile_and_jump(0)?;

            // Interpreter entries: load the cached registers of the entry
            // point's state from memory.
            self.switch_to(dispatch);
            let mut stubs = Vec::new();
            for &epc in &self.an.entries {
                stubs.push((epc, self.b.create_block()));
            }
            let calls: Vec<ir::BlockCall> = std::iter::once(stubs[0].1)
                .chain(stubs.iter().map(|s| s.1))
                .map(|blk| self.b.func.dfg.block_call(blk, NOARGS))
                .collect();
            let def = self.b.func.dfg.block_call(stubs[0].1, NOARGS);
            let jt = self.b.create_jump_table(JumpTableData::new(def, &calls));
            let idx = self.b.ins().ireduce(types::I32, entryp);
            self.b.ins().br_table(idx, jt);
            for (epc, blk) in stubs {
                self.switch_to(blk);
                self.st = RegStates::new(vec![MEM; self.an.nregs]);
                let bi = self.an.block_of[epc];
                self.raw_fuel = Some(fuelp);
                self.pc = epc;
                for r in 0..self.an.nregs {
                    if let Ab::Reg(k) = self.an.entry[bi][r] {
                        self.get(r, k).ok_or("entry class")?;
                        if self.over {
                            return Err("too large".to_string());
                        }
                    }
                }
                self.raw_fuel = None;
                self.reconcile_and_jump(epc)?;
            }
        }

        // The body: every block in order; a versioned loop as its
        // pre-header, then its hoisted copy, then its plain copy.
        let mut bi = 0;
        while bi < self.an.blocks.len() {
            if let Some(v) = self.versions.iter().position(|v| v.header == bi) {
                self.preheader(v)?;
                let (h, last) = (self.versions[v].header, self.versions[v].last);
                let (e, test) = (self.versions[v].entry, self.versions[v].test);
                if e != h {
                    // The inverted loop's test, entered from outside (no
                    // hoisted facts there).
                    self.copy = None;
                    let base = std::mem::take(&mut self.base);
                    self.translate_block(e, test)?;
                    self.base = base;
                }
                for hoisted in [true, false] {
                    if !hoisted {
                        if self.base_lost {
                            return Err("a hoisted loop fact was lost".to_string());
                        }
                        self.base = Facts::default();
                    }
                    self.copy = Some((v, hoisted));
                    for x in h..=last {
                        let blk = if hoisted {
                            self.versions[v].a[x - h]
                        } else {
                            self.versions[v].b[x - h]
                        };
                        self.translate_block(x, blk)?;
                    }
                }
                self.copy = None;
                bi = last + 1;
                continue;
            }
            let blk = self.blocks[bi];
            self.translate_block(bi, blk)?;
            bi += 1;
        }
        Ok(())
    }

    /// The entry state of block `bi` in the copy being translated: the
    /// plain copy of a versioned loop uses the states without loop-header
    /// preferences.
    fn entry_state(&self, bi: usize) -> &'c [Ab] {
        let an: &'c Analysis = self.an;
        if let (false, Some((v, false))) = (an.entry_plain.is_empty(), self.copy) {
            let ver = &self.versions[v];
            if (ver.header..=ver.last).contains(&bi) {
                return &an.entry_plain[bi];
            }
        }
        &an.entry[bi]
    }

    /// The machine block an edge to block `bi` from the current point
    /// goes to: inside a loop copy, that copy's block; into a versioned
    /// loop from outside, its pre-header (or the extra copy of its test,
    /// for an inverted loop).
    fn target_of(&self, bi: usize) -> ir::Block {
        if let Some((v, hoisted)) = self.copy {
            let ver = &self.versions[v];
            if (ver.header..=ver.last).contains(&bi) {
                return if hoisted {
                    ver.a[bi - ver.header]
                } else {
                    ver.b[bi - ver.header]
                };
            }
        }
        for v in &self.versions {
            if v.header == bi {
                return v.pre;
            }
            if v.entry == bi {
                return v.test;
            }
        }
        self.blocks[bi]
    }

    /// Records the current facts on an edge into `blk` (see
    /// [`Self::entry_facts`]).
    fn record_edge(&mut self, blk: ir::Block) {
        if !self.recording || self.dead {
            return;
        }
        match self.incoming.get_mut(&blk) {
            Some(f) => {
                let cur = self.facts.clone();
                f.meet(&cur);
            }
            None => {
                self.incoming.insert(blk, self.facts.clone());
            }
        }
    }

    /// The guard facts at the entry of block `bi` (machine block `blk`):
    /// the forward dataflow of `docs/spark/jit.md` ("Facts across
    /// blocks"). An entry point (reached from entry stubs, which prove
    /// nothing) or a loop header reached by a back edge starts with the
    /// facts of the hoisted copy it belongs to, if any (its pre-header
    /// proved them and nothing in the loop kills them); every other block
    /// with the meet of the facts on its incoming edges, all of which come
    /// from blocks translated before it (forward edges).
    fn entry_facts(&mut self, bi: usize, blk: ir::Block) -> Facts {
        let b = &self.an.blocks[bi];
        let entry = self.an.entries.binary_search(&b.start).is_ok();
        let back = b.preds.iter().any(|&p| p >= bi);
        let carried = self.incoming.remove(&blk);
        if entry || back {
            return self.base.clone();
        }
        let f = carried.unwrap_or_default();
        self.facts_carried += f.count().saturating_sub(self.base.count());
        f
    }

    /// Translates block `bi` into machine block `blk`.
    fn translate_block(&mut self, bi: usize, blk: ir::Block) -> R<()> {
        let entry_state = self.entry_state(bi);
        if entry_state.iter().all(|a| *a == Ab::Unset) && self.an.nregs > 0 {
            return Ok(());
        }
        self.switch_to(blk);
        self.facts = self.entry_facts(bi, blk);
        let clean: Vec<bool> = (0..self.an.nregs)
            .map(|r| self.must_be_clean(bi, r))
            .collect();
        self.st = RegStates::new(
            entry_state
                .iter()
                .enumerate()
                .map(|(r, a)| match a {
                    Ab::Reg(k) => Rs {
                        k: Some(*k),
                        dirty: !clean[r],
                        heap: false,
                    },
                    Ab::Plain => Rs {
                        k: None,
                        dirty: false,
                        heap: false,
                    },
                    Ab::Mem | Ab::Unset => MEM,
                })
                .collect(),
        );
        self.dead = false;
        let (start, end) = (self.an.blocks[bi].start, self.an.blocks[bi].end);
        for pc in start..end {
            self.pc = pc;
            if self.an.seg_start[pc] {
                self.charge(pc);
            }
            self.instr(pc)?;
            // Stop translating as soon as the function is over a
            // limit (bounds the work spent on a refused function).
            if self.over_limit() {
                return Err("too large".to_string());
            }
            if self.dead {
                break;
            }
        }
        if !self.dead {
            // Falls through to the next block.
            self.jump_to(end)?;
        }
        Ok(())
    }

    /// The pre-header of versioned loop `v`: every edge into the loop
    /// from outside (entry stubs included) arrives here, in the loop
    /// header's state. It checks, once, the guards the hoisted copy then
    /// leaves out (each array's tag, storage kind and borrow state; that
    /// every value a counted loop's counter takes indexes it in bounds;
    /// that no write-back sequence is open) and enters the hoisted copy
    /// with those facts, or the plain copy, which checks everything as
    /// usual, if one fails. Nothing here has an effect the interpreter
    /// could see: a failed check only selects the slower copy.
    #[allow(clippy::too_many_lines)]
    fn preheader(&mut self, v: usize) -> R<()> {
        let (h, pre, to_b, a0, b0, plan) = {
            let ver = &self.versions[v];
            (ver.header, ver.pre, ver.to_b, ver.a[0], ver.b[0], ver.plan)
        };
        let lp = self.an.loops.get(plan).ok_or("loop plan")?.clone();
        // The plain copy's ways in: counted, then its header (or test).
        self.switch_to(to_b);
        self.count_loop(1);
        self.b.ins().jump(b0, NOARGS);
        let ver = &self.versions[v];
        if ver.entry != ver.header {
            let (t, bt) = (ver.to_b_test, ver.b[ver.entry - ver.header]);
            self.switch_to(t);
            self.count_loop(1);
            self.b.ins().jump(bt, NOARGS);
        }
        // The pre-header, in the header's state (as `translate_block`).
        self.switch_to(pre);
        let cut = self.dirty_cut[h];
        self.st = RegStates::new(
            self.an.entry[h]
                .iter()
                .enumerate()
                .map(|(r, a)| match a {
                    Ab::Reg(k) => Rs {
                        k: Some(*k),
                        dirty: r < cut,
                        heap: false,
                    },
                    Ab::Plain => Rs {
                        k: None,
                        dirty: false,
                        heap: false,
                    },
                    Ab::Mem | Ab::Unset => MEM,
                })
                .collect(),
        );
        self.dead = false;
        self.pc = self.an.blocks[h].start;
        let on = Fail::Slow(to_b);
        // The counter's values, if they are in machine registers.
        let counter = lp.counted.and_then(|c| {
            let get = |t: &Self, r: usize| match t.st[r].k {
                Some(Class::Int) => Some(r),
                _ => None,
            };
            let x = get(self, c.counter)?;
            let end = get(self, c.counter + 1)?;
            let step = if c.step {
                Some(get(self, c.counter + 2)?)
            } else {
                None
            };
            Some((x, end, step))
        });
        if let Some(l) = self.lay {
            let l = *l;
            for arr in &lp.arrays {
                let src = match arr.src {
                    analysis::HoistSrc::Reg(r) => ArrSrc::Reg(r),
                    analysis::HoistSrc::Global(g) => ArrSrc::Global(g),
                };
                let kind = match arr.kind {
                    analysis::HoistKind::Plain(k) => raw_kind(k),
                    analysis::HoistKind::Values => KIND_VALUES,
                };
                let Some((p, off)) = self.arr_slot(src) else {
                    continue;
                };
                let (data, len) = self.load_array(&l, p, off, kind, arr.write, on);
                let key = self.arr_key(src);
                self.facts.arrs.push(ArrFact {
                    key,
                    kind,
                    write: arr.write,
                    data,
                    len,
                });
                if let (true, Some((x, end, step))) = (arr.ranged, counter) {
                    // Every value the counter takes at the header lies in
                    // `[x, max(x + 1, end))` (it only grows, by `ForLoop`,
                    // and stays below `end`; a positive step for stepped
                    // loops): all of them are below `len` if `x` is (as
                    // an unsigned number, so `x >= 0` too) and `end` is at
                    // most `len`.
                    let xv = self.read_var(x, Class::Int)[0];
                    let ev = self.read_var(end, Class::Int)[0];
                    let mut bad = self
                        .b
                        .ins()
                        .icmp(IntCC::UnsignedGreaterThanOrEqual, xv, len);
                    let over = self.b.ins().icmp(IntCC::SignedGreaterThan, ev, len);
                    bad = self.b.ins().bor(bad, over);
                    if let Some(sr) = step {
                        let sv = self.read_var(sr, Class::Int)[0];
                        let down = self.b.ins().icmp_imm_s(IntCC::SignedLessThanOrEqual, sv, 0);
                        bad = self.b.ins().bor(bad, down);
                    }
                    self.check(bad, on);
                    let idx_gen = self.gen_of(x);
                    self.facts.ranges.push(RangeFact {
                        arr: key,
                        idx: x,
                        idx_gen,
                    });
                }
            }
        }
        if lp.no_critical {
            let crit = self
                .b
                .ins()
                .load(types::I8, flags(), self.ctxv, OFF_CRITICAL);
            self.check(crit, on);
            self.facts.no_critical = true;
        }
        self.count_loop(0);
        self.base = self.facts.clone();
        self.b.ins().jump(a0, NOARGS);
        self.dead = true;
        Ok(())
    }

    /// Counts a loop entry (`which`: 0 hoisted copy, 1 plain copy) in
    /// `ctx.loop_counts`.
    fn count_loop(&mut self, which: i32) {
        let ctxv = self.ctxv;
        let off = ctx::OFF_LOOP_COUNTS + 8 * which;
        let n = self.b.ins().load(types::I64, flags(), ctxv, off);
        let n = self.b.ins().iadd_imm_s(n, 1);
        self.b.ins().store(flags(), n, ctxv, off);
    }

    /// Charges the fuel segment starting at `pc`. At a check point
    /// (`analysis::fuel_checks`) it first leaves before `pc`, with the
    /// fuel unchanged, unless the budget covers every charge up to the
    /// next check point; elsewhere a dominating check has covered it.
    /// Such an exit is soft: running out of budget says nothing about the
    /// code.
    fn charge(&mut self, pc: usize) {
        let n = i64::from(self.an.charged_after[pc]);
        let f = self.fuel_val();
        let need = i64::from(self.an.fuel_check[pc]);
        let tested = self.checked_at.take() == Some(pc);
        if need > 0 && !tested {
            let short = self.b.ins().icmp_imm_s(IntCC::SignedLessThan, f, need);
            self.raw_fuel = Some(f);
            self.guard_soft(short, pc, ctx::SOFT_LIMIT);
            self.raw_fuel = None;
        }
        let nf = self.b.ins().iadd_imm_s(f, -n);
        self.set_fuel(nf);
    }

    // ---- instructions ----

    /// Plain operand or forced exit: `let Some(v) = op!(r, k) else return`.
    fn op(&mut self, r: Reg, k: Class) -> Option<Vec<ir::Value>> {
        let v = self.get(usize::from(r), k);
        if v.is_none() {
            let pc = self.pc;
            self.force_deopt(pc);
        }
        v
    }

    fn op1(&mut self, r: Reg, k: Class) -> Option<ir::Value> {
        self.op(r, k).map(|v| v[0])
    }

    fn fconst(&mut self, k: u16) -> Option<f64> {
        let c = self.f.fconsts.get(usize::from(k)).copied();
        if c.is_none() {
            let pc = self.pc;
            self.force_deopt(pc);
        }
        c
    }

    fn iconst_pool(&mut self, k: u16) -> Option<i64> {
        let c = self.f.iconsts.get(usize::from(k)).copied();
        if c.is_none() {
            let pc = self.pc;
            self.force_deopt(pc);
        }
        c
    }

    /// Binary int operation.
    fn int2(
        &mut self,
        dst: Reg,
        a: Reg,
        b: Reg,
        op: impl FnOnce(&mut Self, ir::Value, ir::Value) -> Option<ir::Value>,
    ) {
        let Some(x) = self.op1(a, Class::Int) else {
            return;
        };
        let Some(y) = self.op1(b, Class::Int) else {
            return;
        };
        if let Some(v) = op(self, x, y) {
            self.def(usize::from(dst), Class::Int, &[v]);
        }
    }

    fn float2(
        &mut self,
        dst: Reg,
        a: Reg,
        b: Reg,
        op: impl FnOnce(&mut Self, ir::Value, ir::Value) -> ir::Value,
    ) {
        let Some(x) = self.op1(a, Class::Float) else {
            return;
        };
        let Some(y) = self.op1(b, Class::Float) else {
            return;
        };
        let v = op(self, x, y);
        self.def(usize::from(dst), Class::Float, &[v]);
    }

    fn cmp_int(&mut self, dst: Reg, a: Reg, b: Reg, cc: IntCC) {
        let Some(x) = self.op1(a, Class::Int) else {
            return;
        };
        let Some(y) = self.op1(b, Class::Int) else {
            return;
        };
        let v = self.b.ins().icmp(cc, x, y);
        self.def(usize::from(dst), Class::Bool, &[v]);
    }

    fn cmp_imm(&mut self, dst: Reg, a: Reg, imm: i16, cc: IntCC) {
        let Some(x) = self.op1(a, Class::Int) else {
            return;
        };
        let v = self.b.ins().icmp_imm_s(cc, x, i64::from(imm));
        self.def(usize::from(dst), Class::Bool, &[v]);
    }

    fn cmp_float(&mut self, dst: Reg, a: Reg, b: Reg, cc: FloatCC) {
        let Some(x) = self.op1(a, Class::Float) else {
            return;
        };
        let Some(y) = self.op1(b, Class::Float) else {
            return;
        };
        let v = self.b.ins().fcmp(cc, x, y);
        self.def(usize::from(dst), Class::Bool, &[v]);
    }

    fn cmp_fk(&mut self, dst: Reg, a: Reg, k: u16, cc: FloatCC) {
        let Some(x) = self.op1(a, Class::Float) else {
            return;
        };
        let Some(c) = self.fconst(k) else { return };
        let y = self.b.ins().f64const(c);
        let v = self.b.ins().fcmp(cc, x, y);
        self.def(usize::from(dst), Class::Bool, &[v]);
    }

    fn fk(
        &mut self,
        dst: Reg,
        a: Reg,
        k: u16,
        op: fn(&mut FunctionBuilder<'_>, ir::Value, ir::Value) -> ir::Value,
    ) {
        let Some(x) = self.op1(a, Class::Float) else {
            return;
        };
        let Some(c) = self.fconst(k) else { return };
        let y = self.b.ins().f64const(c);
        let v = op(self.b, x, y);
        self.def(usize::from(dst), Class::Float, &[v]);
    }

    /// Componentwise vector operation (`b_scalar`: the right operand is a
    /// float, converted to `f32` like `x as f32`).
    fn vec_op(
        &mut self,
        k: Class,
        dst: Reg,
        a: Reg,
        b: Reg,
        b_scalar: bool,
        op: fn(&mut FunctionBuilder<'_>, ir::Value, ir::Value) -> ir::Value,
    ) {
        let Some(x) = self.op(a, k) else { return };
        let ys = if b_scalar {
            let Some(y) = self.op1(b, Class::Float) else {
                return;
            };
            let y = self.b.ins().fdemote(types::F32, y);
            vec![y; k.width()]
        } else {
            let Some(y) = self.op(b, k) else { return };
            y
        };
        let out: Vec<ir::Value> = x.iter().zip(&ys).map(|(p, q)| op(self.b, *p, *q)).collect();
        self.def(usize::from(dst), k, &out);
    }

    fn vec_k(
        &mut self,
        k: Class,
        dst: Reg,
        a: Reg,
        c: u16,
        op: fn(&mut FunctionBuilder<'_>, ir::Value, ir::Value) -> ir::Value,
    ) {
        let Some(x) = self.op(a, k) else { return };
        let Some(c) = self.fconst(c) else { return };
        let y = self.b.ins().f32const(c as f32);
        let out: Vec<ir::Value> = x.iter().map(|p| op(self.b, *p, y)).collect();
        self.def(usize::from(dst), k, &out);
    }

    /// Integer division or remainder by `y` (not zero: checked before),
    /// wrapping like `wrapping_div`/`wrapping_rem`.
    fn divrem(&mut self, x: ir::Value, y: ir::Value, div: bool) -> ir::Value {
        let m1 = self.b.ins().icmp_imm_s(IntCC::Equal, y, -1);
        let one = self.i64c(1);
        let safe = self.b.ins().select(m1, one, y);
        if div {
            let q = self.b.ins().sdiv(x, safe);
            let n = self.b.ins().ineg(x);
            self.b.ins().select(m1, n, q)
        } else {
            let r = self.b.ins().srem(x, safe);
            let z = self.i64c(0);
            self.b.ins().select(m1, z, r)
        }
    }

    /// `glam`'s `dot` of two vectors: `((x0*y0) + (x1*y1)) + ...` in `f32`.
    fn dot(&mut self, x: &[ir::Value], y: &[ir::Value]) -> ir::Value {
        let mut acc = self.b.ins().fmul(x[0], y[0]);
        for i in 1..x.len() {
            let p = self.b.ins().fmul(x[i], y[i]);
            acc = self.b.ins().fadd(acc, p);
        }
        acc
    }

    /// Tag check of a component access on a value in memory: leaves
    /// unless the slot holds a vector or quaternion with component `comp`.
    fn guard_comp_tag(&mut self, r: usize, comp: u8) {
        let base = self.basev;
        let tag = self.load_tag(base, Self::slot_off(r));
        let (lo, n) = match comp {
            0 | 1 => (TAG_VEC2, 2),
            2 => (TAG_VEC3, 1),
            _ => (TAG_QUAT, 0),
        };
        let t = self.b.ins().iadd_imm_s(tag, -i64::from(lo));
        let t = self.b.ins().uextend(types::I32, t);
        let t = self.b.ins().band_imm_s(t, 0xff);
        let bad = self.b.ins().icmp_imm_s(IntCC::UnsignedGreaterThan, t, n);
        let pc = self.pc;
        self.guard(bad, pc);
    }

    /// Runs the instruction through the step helper (`plan` Step/Copy).
    fn step(&mut self, pc: usize, e: &analysis::Effect) -> R<()> {
        self.limit_dirty(pc);
        for &(r, u) in &e.uses {
            if matches!(u, Use::Mem | Use::Peek) {
                self.flush(usize::from(r));
            }
        }
        // Window instructions may read further than their declared uses;
        // write back every dirty register from the window start.
        if let Instr::CallBuiltin { args, .. } | Instr::CallHost { args, .. } = self.f.code[pc] {
            for r in usize::from(args)..self.an.nregs {
                self.flush(r);
            }
        }
        let rest = i64::from(self.an.charged_after[pc]) - 1;
        let f = self.fuel_val();
        let fin = self.b.ins().iadd_imm_s(f, rest);
        let fi = self.i64c(self.fidx as i64);
        let pcv = self.i64c(pc as i64);
        let (ctxv, base) = (self.ctxv, self.basev);
        let i64t = types::I64;
        let sig = self.sig("step", &[i64t; 5], &[i64t]);
        let res = self.call_helper(sig, self.h.step, &[ctxv, base, fi, pcv, fin]);
        let r = res[0];
        // r < 0: -1 fault (recorded), -2 deoptimize (nothing happened).
        let neg = self.b.ins().icmp_imm_s(IntCC::SignedLessThan, r, 0);
        let all = self.exit_regs(pc);
        let regs = self.anchor_regs(&all);
        let (_, ok, _) = self.brif_cold(neg, &regs, &[]);
        let is_deopt = self.b.ins().icmp_imm_s(IntCC::Equal, r, -2);
        let d = self.b.create_block();
        self.b.set_cold_block(d);
        let fl = self.fail_blk;
        self.b.ins().brif(is_deopt, d, NOARGS, fl, NOARGS);
        self.switch_in_cold(d);
        self.jump_exit(pc);
        self.b.seal_block(ok);
        self.switch_to(ok);
        let nf = self.b.ins().iadd_imm_s(r, -rest);
        self.set_fuel(nf);
        if let Some(from) = e.clobber_from {
            for r in usize::from(from)..self.an.nregs {
                self.def_mem(r);
            }
        }
        for &(r, _) in &e.defs {
            self.def_mem(usize::from(r));
        }
        self.cover_after(pc);
        // Conditional iteration instructions: the helper left the decision.
        if let Instr::ForEach { target, .. } | Instr::ForMap { target, .. } = self.f.code[pc] {
            let s = self.b.ins().load(types::I64, flags(), ctxv, OFF_SCRATCH);
            self.branch(s, target as usize, pc + 1)?;
        }
        Ok(())
    }

    /// Translates the instruction at `pc`, then ends the facts
    /// `analysis::fact_kills` says it may invalidate. In a hoisted loop
    /// copy, checks that the pre-header's facts survived wherever that
    /// function says nothing kills them.
    fn instr(&mut self, pc: usize) -> R<()> {
        self.covered_store = false;
        let instr = self.f.code[pc];
        let plan = analysis::effect(
            &analysis::Ctx {
                module: self.module,
                f: self.f,
                inline: self.an.inline,
                spec: &self.an.spec,
            },
            pc,
            &instr,
            &St(&self.st.st),
        )
        .plan;
        self.instr_inner(pc)?;
        let kills = analysis::fact_kills(&self.f.code[pc], plan, self.covered_store);
        if kills.all {
            self.facts = Facts::default();
        } else if matches!(self.copy, Some((_, true)))
            && !self.dead
            && !self.facts.keeps(&self.base)
        {
            self.base_lost = true;
        }
        Ok(())
    }

    #[allow(clippy::too_many_lines)]
    fn instr_inner(&mut self, pc: usize) -> R<()> {
        use Class as K;
        use Instr as I;
        let instr = self.f.code[pc];
        let e = analysis::effect(
            &analysis::Ctx {
                module: self.module,
                f: self.f,
                inline: self.an.inline,
                spec: &self.an.spec,
            },
            pc,
            &instr,
            &St(&self.st.st),
        );
        if e.plan == Plan::Inline {
            return self.inline(pc, &e);
        }
        if matches!(e.plan, Plan::Step | Plan::Copy) {
            if self.lean(pc, &e)? {
                return Ok(());
            }
            return self.step(pc, &e);
        }
        let u = usize::from;
        match instr {
            I::Move { dst, src } => {
                if dst != src {
                    let Some(k) = self.st[u(src)].k else {
                        return Err("move plan".to_string());
                    };
                    let Some(v) = self.op(src, k) else {
                        return Ok(());
                    };
                    self.def(u(dst), k, &v);
                }
            }
            I::LoadInt { dst, value } => {
                let v = self.i64c(i64::from(value));
                self.def(u(dst), K::Int, &[v]);
            }
            I::LoadBool { dst, value } => {
                let v = self.b.ins().iconst(types::I8, i64::from(value));
                self.def(u(dst), K::Bool, &[v]);
            }
            I::LoadSelf { dst } => {
                let v = self.b.ins().load(types::I64, flags(), self.ctxv, OFF_SELF);
                self.def(u(dst), K::Entity, &[v]);
            }
            I::LoadConst { dst, idx } => {
                let Some(c) = self.f.consts.get(usize::from(idx)) else {
                    self.force_deopt(pc);
                    return Ok(());
                };
                let (k, vals) = self.const_vals(c).ok_or("constant plan")?;
                self.def(u(dst), k, &vals);
            }
            I::GetGlobal { dst, idx } => {
                let k = self.global_class(idx).ok_or("global plan")?;
                let g = self
                    .b
                    .ins()
                    .load(types::I64, flags(), self.ctxv, OFF_GLOBALS);
                let off = i32::from(idx) * SLOT;
                let tag = self.load_tag(g, off);
                let bad = self
                    .b
                    .ins()
                    .icmp_imm_s(IntCC::NotEqual, tag, i64::from(class_tag(k)));
                self.guard(bad, pc);
                let vals: Vec<ir::Value> = class_types(k)
                    .iter()
                    .enumerate()
                    .map(|(i, t)| self.b.ins().load(*t, flags(), g, off + comp_offset(k, i)))
                    .collect();
                self.def(u(dst), k, &vals);
            }
            I::SetGlobal { idx, src } => {
                let k = self.global_class(idx).ok_or("global plan")?;
                let Some(v) = self.op(src, k) else {
                    return Ok(());
                };
                let g = self
                    .b
                    .ins()
                    .load(types::I64, flags(), self.ctxv, OFF_GLOBALS);
                let off = i32::from(idx) * SLOT;
                self.drop_check_at(g, off, false);
                store_value(self.b, k, &v, g, off);
                // End of a write-back sequence: raise a deferred fault.
                let crit = self
                    .b
                    .ins()
                    .load(types::I8, flags(), self.ctxv, OFF_CRITICAL);
                let (_, cont, _) = self.brif_cold(crit, &[], &[]);
                // The fault is past `pc`: what the segment charged beyond
                // it is not spent (as in `end_critical_check`).
                let rest = i64::from(self.an.charged_after[pc]) - 1;
                let f = self.fuel_val();
                let f = self.b.ins().iadd_imm_s(f, rest);
                let fi = self.i64c(self.fidx as i64);
                let pcv = self.i64c(pc as i64);
                let (ctxv, base) = (self.ctxv, self.basev);
                let sig = self.sig("step", &[types::I64; 5], &[types::I64]);
                let r = self.call_helper(sig, self.h.end_critical, &[ctxv, base, fi, pcv, f])[0];
                let neg = self.b.ins().icmp_imm_s(IntCC::SignedLessThan, r, 0);
                let fl = self.fail_blk;
                self.b.ins().brif(neg, fl, NOARGS, cont, NOARGS);
                self.b.seal_block(cont);
                self.switch_to(cont);
            }
            I::IntToFloat { dst, src } => {
                let Some(x) = self.op1(src, K::Int) else {
                    return Ok(());
                };
                let v = self.b.ins().fcvt_from_sint(types::F64, x);
                self.def(u(dst), K::Float, &[v]);
            }
            I::Not { dst, src } => {
                let Some(x) = self.op1(src, K::Bool) else {
                    return Ok(());
                };
                let v = self.b.ins().bxor_imm_s(x, 1);
                self.def(u(dst), K::Bool, &[v]);
            }
            I::NegInt { dst, src } => {
                let Some(x) = self.op1(src, K::Int) else {
                    return Ok(());
                };
                let v = self.b.ins().ineg(x);
                self.def(u(dst), K::Int, &[v]);
            }
            I::NegFloat { dst, src } => {
                let Some(x) = self.op1(src, K::Float) else {
                    return Ok(());
                };
                let v = self.b.ins().fneg(x);
                self.def(u(dst), K::Float, &[v]);
            }
            I::NegVec2 { dst, src } | I::NegVec3 { dst, src } => {
                let k = if matches!(instr, I::NegVec2 { .. }) {
                    K::Vec2
                } else {
                    K::Vec3
                };
                let Some(x) = self.op(src, k) else {
                    return Ok(());
                };
                let out: Vec<ir::Value> = x.iter().map(|v| self.b.ins().fneg(*v)).collect();
                self.def(u(dst), k, &out);
            }
            I::AddInt { dst, a, b } => self.int2(dst, a, b, |t, x, y| Some(t.b.ins().iadd(x, y))),
            I::SubInt { dst, a, b } => self.int2(dst, a, b, |t, x, y| Some(t.b.ins().isub(x, y))),
            I::MulInt { dst, a, b } => self.int2(dst, a, b, |t, x, y| Some(t.b.ins().imul(x, y))),
            I::BitAnd { dst, a, b } => self.int2(dst, a, b, |t, x, y| Some(t.b.ins().band(x, y))),
            I::BitOr { dst, a, b } => self.int2(dst, a, b, |t, x, y| Some(t.b.ins().bor(x, y))),
            I::BitXor { dst, a, b } => self.int2(dst, a, b, |t, x, y| Some(t.b.ins().bxor(x, y))),
            I::Shl { dst, a, b } | I::Shr { dst, a, b } => {
                let left = matches!(instr, I::Shl { .. });
                self.int2(dst, a, b, |t, x, y| {
                    let bad =
                        t.b.ins()
                            .icmp_imm_s(IntCC::UnsignedGreaterThanOrEqual, y, 64);
                    t.guard(bad, pc);
                    Some(if left {
                        t.b.ins().ishl(x, y)
                    } else {
                        t.b.ins().sshr(x, y)
                    })
                });
            }
            I::DivInt { dst, a, b } | I::RemInt { dst, a, b } => {
                let div = matches!(instr, I::DivInt { .. });
                self.int2(dst, a, b, |t, x, y| {
                    let bad = t.b.ins().icmp_imm_s(IntCC::Equal, y, 0);
                    t.guard(bad, pc);
                    Some(t.divrem(x, y, div))
                });
            }
            I::AddFloat { dst, a, b } => self.float2(dst, a, b, |t, x, y| t.b.ins().fadd(x, y)),
            I::SubFloat { dst, a, b } => self.float2(dst, a, b, |t, x, y| t.b.ins().fsub(x, y)),
            I::MulFloat { dst, a, b } => self.float2(dst, a, b, |t, x, y| t.b.ins().fmul(x, y)),
            I::DivFloat { dst, a, b } => self.float2(dst, a, b, |t, x, y| t.b.ins().fdiv(x, y)),
            I::RemFloat { dst, a, b } => self.float2(dst, a, b, |t, x, y| {
                let sig = t.sig("fmod", &[types::F64, types::F64], &[types::F64]);
                // `x % y` on two floats: touches no memory.
                t.call_pure(sig, t.h.fmod, &[x, y])[0]
            }),
            I::LtInt { dst, a, b } => self.cmp_int(dst, a, b, IntCC::SignedLessThan),
            I::LeInt { dst, a, b } => self.cmp_int(dst, a, b, IntCC::SignedLessThanOrEqual),
            I::EqInt { dst, a, b } => self.cmp_int(dst, a, b, IntCC::Equal),
            I::NeInt { dst, a, b } => self.cmp_int(dst, a, b, IntCC::NotEqual),
            I::LtFloat { dst, a, b } => self.cmp_float(dst, a, b, FloatCC::LessThan),
            I::LeFloat { dst, a, b } => self.cmp_float(dst, a, b, FloatCC::LessThanOrEqual),
            I::EqFloat { dst, a, b } => self.cmp_float(dst, a, b, FloatCC::Equal),
            I::NeFloat { dst, a, b } => self.cmp_float(dst, a, b, FloatCC::NotEqual),
            I::Eq { dst, a, b } | I::Ne { dst, a, b } => {
                let k = self.st[u(a)].k.ok_or("eq plan")?;
                let Some(x) = self.op(a, k) else {
                    return Ok(());
                };
                let Some(y) = self.op(b, k) else {
                    return Ok(());
                };
                let mut acc: Option<ir::Value> = None;
                for (p, q) in x.iter().zip(&y) {
                    let c = match k {
                        K::Float | K::Vec2 | K::Vec3 | K::Quat => {
                            self.b.ins().fcmp(FloatCC::Equal, *p, *q)
                        }
                        _ => self.b.ins().icmp(IntCC::Equal, *p, *q),
                    };
                    acc = Some(match acc {
                        Some(a) => self.b.ins().band(a, c),
                        None => c,
                    });
                }
                let mut v = acc.ok_or("empty value")?;
                if matches!(instr, I::Ne { .. }) {
                    v = self.b.ins().bxor_imm_s(v, 1);
                }
                self.def(u(dst), K::Bool, &[v]);
            }
            I::AddVec2 { dst, a, b } => {
                self.vec_op(K::Vec2, dst, a, b, false, |b, x, y| b.ins().fadd(x, y))
            }
            I::SubVec2 { dst, a, b } => {
                self.vec_op(K::Vec2, dst, a, b, false, |b, x, y| b.ins().fsub(x, y))
            }
            I::MulVec2 { dst, a, b } => {
                self.vec_op(K::Vec2, dst, a, b, false, |b, x, y| b.ins().fmul(x, y))
            }
            I::DivVec2 { dst, a, b } => {
                self.vec_op(K::Vec2, dst, a, b, false, |b, x, y| b.ins().fdiv(x, y))
            }
            I::MulVec2Float { dst, a, b } => {
                self.vec_op(K::Vec2, dst, a, b, true, |b, x, y| b.ins().fmul(x, y))
            }
            I::DivVec2Float { dst, a, b } => {
                self.vec_op(K::Vec2, dst, a, b, true, |b, x, y| b.ins().fdiv(x, y))
            }
            I::AddVec3 { dst, a, b } => {
                self.vec_op(K::Vec3, dst, a, b, false, |b, x, y| b.ins().fadd(x, y))
            }
            I::SubVec3 { dst, a, b } => {
                self.vec_op(K::Vec3, dst, a, b, false, |b, x, y| b.ins().fsub(x, y))
            }
            I::MulVec3 { dst, a, b } => {
                self.vec_op(K::Vec3, dst, a, b, false, |b, x, y| b.ins().fmul(x, y))
            }
            I::DivVec3 { dst, a, b } => {
                self.vec_op(K::Vec3, dst, a, b, false, |b, x, y| b.ins().fdiv(x, y))
            }
            I::MulVec3Float { dst, a, b } => {
                self.vec_op(K::Vec3, dst, a, b, true, |b, x, y| b.ins().fmul(x, y))
            }
            I::DivVec3Float { dst, a, b } => {
                self.vec_op(K::Vec3, dst, a, b, true, |b, x, y| b.ins().fdiv(x, y))
            }
            I::AddIntImm { dst, a, imm } => {
                let Some(x) = self.op1(a, K::Int) else {
                    return Ok(());
                };
                let v = self.b.ins().iadd_imm_s(x, i64::from(imm));
                self.def(u(dst), K::Int, &[v]);
            }
            I::LtIntImm { dst, a, imm } => self.cmp_imm(dst, a, imm, IntCC::SignedLessThan),
            I::LeIntImm { dst, a, imm } => self.cmp_imm(dst, a, imm, IntCC::SignedLessThanOrEqual),
            I::GtIntImm { dst, a, imm } => self.cmp_imm(dst, a, imm, IntCC::SignedGreaterThan),
            I::GeIntImm { dst, a, imm } => {
                self.cmp_imm(dst, a, imm, IntCC::SignedGreaterThanOrEqual);
            }
            I::EqIntImm { dst, a, imm } => self.cmp_imm(dst, a, imm, IntCC::Equal),
            I::NeIntImm { dst, a, imm } => self.cmp_imm(dst, a, imm, IntCC::NotEqual),
            I::AddFloatK { dst, a, k } => self.fk(dst, a, k, |b, x, y| b.ins().fadd(x, y)),
            I::SubFloatK { dst, a, k } => self.fk(dst, a, k, |b, x, y| b.ins().fsub(x, y)),
            I::MulFloatK { dst, a, k } => self.fk(dst, a, k, |b, x, y| b.ins().fmul(x, y)),
            I::DivFloatK { dst, a, k } => self.fk(dst, a, k, |b, x, y| b.ins().fdiv(x, y)),
            I::MulIntK { dst, a, k } => {
                let Some(x) = self.op1(a, K::Int) else {
                    return Ok(());
                };
                let Some(c) = self.iconst_pool(k) else {
                    return Ok(());
                };
                let y = self.i64c(c);
                let v = self.b.ins().imul(x, y);
                self.def(u(dst), K::Int, &[v]);
            }
            I::DivIntK { dst, a, k } | I::RemIntK { dst, a, k } => {
                let div = matches!(instr, I::DivIntK { .. });
                let Some(x) = self.op1(a, K::Int) else {
                    return Ok(());
                };
                let Some(c) = self.iconst_pool(k) else {
                    return Ok(());
                };
                if c == 0 {
                    self.force_deopt(pc);
                    return Ok(());
                }
                let v = if c == -1 {
                    if div {
                        self.b.ins().ineg(x)
                    } else {
                        self.i64c(0)
                    }
                } else {
                    let y = self.i64c(c);
                    if div {
                        self.b.ins().sdiv(x, y)
                    } else {
                        self.b.ins().srem(x, y)
                    }
                };
                self.def(u(dst), K::Int, &[v]);
            }
            I::MulVec2FloatK { dst, a, k } => {
                self.vec_k(K::Vec2, dst, a, k, |b, x, y| b.ins().fmul(x, y))
            }
            I::DivVec2FloatK { dst, a, k } => {
                self.vec_k(K::Vec2, dst, a, k, |b, x, y| b.ins().fdiv(x, y))
            }
            I::MulVec3FloatK { dst, a, k } => {
                self.vec_k(K::Vec3, dst, a, k, |b, x, y| b.ins().fmul(x, y))
            }
            I::DivVec3FloatK { dst, a, k } => {
                self.vec_k(K::Vec3, dst, a, k, |b, x, y| b.ins().fdiv(x, y))
            }
            I::LtFloatK { dst, a, k } => self.cmp_fk(dst, a, k, FloatCC::LessThan),
            I::LeFloatK { dst, a, k } => self.cmp_fk(dst, a, k, FloatCC::LessThanOrEqual),
            I::GtFloatK { dst, a, k } => self.cmp_fk(dst, a, k, FloatCC::GreaterThan),
            I::GeFloatK { dst, a, k } => self.cmp_fk(dst, a, k, FloatCC::GreaterThanOrEqual),
            I::GetComp { dst, src, comp } => {
                let s = u(src);
                let x = match self.st[s].k {
                    Some(k @ (K::Vec2 | K::Vec3 | K::Quat)) if usize::from(comp) < k.width() => {
                        self.read_var(s, k)[usize::from(comp)]
                    }
                    Some(_) => {
                        self.force_deopt(pc);
                        return Ok(());
                    }
                    None => {
                        self.guard_comp_tag(s, comp);
                        let base = self.basev;
                        self.b.ins().load(
                            types::F32,
                            flags(),
                            base,
                            Self::slot_off(s) + PAYLOAD_F32 + 4 * i32::from(comp),
                        )
                    }
                };
                let v = self.b.ins().fpromote(types::F64, x);
                self.def(u(dst), K::Float, &[v]);
            }
            I::SetComp { dst, comp, src } => {
                let Some(x) = self.op1(src, K::Float) else {
                    return Ok(());
                };
                let x = self.b.ins().fdemote(types::F32, x);
                let d = u(dst);
                match self.st[d].k {
                    Some(k @ (K::Vec2 | K::Vec3 | K::Quat)) if usize::from(comp) < k.width() => {
                        let vars = self.var(d, k);
                        self.b.def_var(vars[usize::from(comp)], x);
                        self.forget_cold(d);
                        self.st.set_dirty(d, true);
                    }
                    Some(_) => self.force_deopt(pc),
                    None => {
                        self.guard_comp_tag(d, comp);
                        let base = self.basev;
                        self.b.ins().store(
                            flags(),
                            x,
                            base,
                            Self::slot_off(d) + PAYLOAD_F32 + 4 * i32::from(comp),
                        );
                    }
                }
            }
            I::Jump { target } => self.jump_to(target as usize)?,
            I::JumpIfFalse { cond, target } | I::JumpIfTrue { cond, target } => {
                let Some(c) = self.op1(cond, K::Bool) else {
                    return Ok(());
                };
                if matches!(instr, I::JumpIfTrue { .. }) {
                    self.branch(c, target as usize, pc + 1)?;
                } else {
                    self.branch(c, pc + 1, target as usize)?;
                }
            }
            I::JumpUnlessLtInt { a, b, target } => {
                self.jint(a, b, target, IntCC::SignedLessThan)?
            }
            I::JumpUnlessLeInt { a, b, target } => {
                self.jint(a, b, target, IntCC::SignedLessThanOrEqual)?;
            }
            I::JumpUnlessEqInt { a, b, target } => self.jint(a, b, target, IntCC::Equal)?,
            I::JumpUnlessNeInt { a, b, target } => self.jint(a, b, target, IntCC::NotEqual)?,
            I::JumpUnlessLtIntImm { a, imm, target } => {
                self.jimm(a, imm, target, IntCC::SignedLessThan)?;
            }
            I::JumpUnlessLeIntImm { a, imm, target } => {
                self.jimm(a, imm, target, IntCC::SignedLessThanOrEqual)?;
            }
            I::JumpUnlessGtIntImm { a, imm, target } => {
                self.jimm(a, imm, target, IntCC::SignedGreaterThan)?;
            }
            I::JumpUnlessGeIntImm { a, imm, target } => {
                self.jimm(a, imm, target, IntCC::SignedGreaterThanOrEqual)?;
            }
            I::JumpUnlessEqIntImm { a, imm, target } => self.jimm(a, imm, target, IntCC::Equal)?,
            I::JumpUnlessNeIntImm { a, imm, target } => {
                self.jimm(a, imm, target, IntCC::NotEqual)?;
            }
            I::JumpUnlessLtFloat { a, b, target } => {
                self.jfloat(a, b, target, FloatCC::LessThan, false)?;
            }
            I::JumpUnlessLeFloat { a, b, target } => {
                self.jfloat(a, b, target, FloatCC::LessThanOrEqual, false)?;
            }
            I::JumpUnlessEqFloat { a, b, target } => {
                self.jfloat(a, b, target, FloatCC::Equal, false)?;
            }
            I::JumpUnlessNeFloat { a, b, target } => {
                self.jfloat(a, b, target, FloatCC::NotEqual, false)?;
            }
            I::JumpIfLtFloat { a, b, target } => {
                self.jfloat(a, b, target, FloatCC::LessThan, true)?
            }
            I::JumpIfLeFloat { a, b, target } => {
                self.jfloat(a, b, target, FloatCC::LessThanOrEqual, true)?;
            }
            I::JumpUnlessLtFloatK { a, k, target } => {
                self.jfk(a, k, target, FloatCC::LessThan, false)?
            }
            I::JumpUnlessLeFloatK { a, k, target } => {
                self.jfk(a, k, target, FloatCC::LessThanOrEqual, false)?;
            }
            I::JumpUnlessGtFloatK { a, k, target } => {
                self.jfk(a, k, target, FloatCC::GreaterThan, false)?;
            }
            I::JumpUnlessGeFloatK { a, k, target } => {
                self.jfk(a, k, target, FloatCC::GreaterThanOrEqual, false)?;
            }
            I::JumpIfLtFloatK { a, k, target } => {
                self.jfk(a, k, target, FloatCC::LessThan, true)?
            }
            I::JumpIfLeFloatK { a, k, target } => {
                self.jfk(a, k, target, FloatCC::LessThanOrEqual, true)?;
            }
            I::JumpIfGtFloatK { a, k, target } => {
                self.jfk(a, k, target, FloatCC::GreaterThan, true)?
            }
            I::JumpIfGeFloatK { a, k, target } => {
                self.jfk(a, k, target, FloatCC::GreaterThanOrEqual, true)?;
            }
            I::ForPrep { counter, target } => {
                let c = counter;
                let Some(x) = self.op1(c, K::Int) else {
                    return Ok(());
                };
                let Some(end) = self.op1(c + 1, K::Int) else {
                    return Ok(());
                };
                let done = self.b.ins().icmp(IntCC::SignedGreaterThanOrEqual, x, end);
                self.branch(done, target as usize, pc + 1)?;
            }
            I::ForLoop { counter, target } => {
                let c = counter;
                let Some(end) = self.op1(c + 1, K::Int) else {
                    return Ok(());
                };
                let Some(x) = self.op1(c, K::Int) else {
                    return Ok(());
                };
                let n = self.b.ins().iadd_imm_s(x, 1);
                self.def(u(c), K::Int, &[n]);
                let more = self.b.ins().icmp(IntCC::SignedLessThan, n, end);
                self.branch(more, target as usize, pc + 1)?;
            }
            I::ForPrepStep { counter, target } => {
                let c = counter;
                let Some(step) = self.op1(c + 2, K::Int) else {
                    return Ok(());
                };
                let zero = self.b.ins().icmp_imm_s(IntCC::Equal, step, 0);
                self.guard(zero, pc);
                let Some(x) = self.op1(c, K::Int) else {
                    return Ok(());
                };
                let Some(end) = self.op1(c + 1, K::Int) else {
                    return Ok(());
                };
                let up = self.b.ins().icmp_imm_s(IntCC::SignedGreaterThan, step, 0);
                let e1 = self.b.ins().icmp(IntCC::SignedGreaterThanOrEqual, x, end);
                let e2 = self.b.ins().icmp(IntCC::SignedLessThanOrEqual, x, end);
                let empty = self.b.ins().select(up, e1, e2);
                self.branch(empty, target as usize, pc + 1)?;
            }
            I::ForLoopStep { counter, target } => {
                let c = counter;
                let Some(end) = self.op1(c + 1, K::Int) else {
                    return Ok(());
                };
                let Some(step) = self.op1(c + 2, K::Int) else {
                    return Ok(());
                };
                let Some(x) = self.op1(c, K::Int) else {
                    return Ok(());
                };
                let (sum, of) = self.b.ins().sadd_overflow(x, step);
                let nx = self.b.ins().select(of, x, sum);
                self.def(u(c), K::Int, &[nx]);
                let up = self.b.ins().icmp_imm_s(IntCC::SignedGreaterThan, step, 0);
                let m1 = self.b.ins().icmp(IntCC::SignedLessThan, sum, end);
                let m2 = self.b.ins().icmp(IntCC::SignedGreaterThan, sum, end);
                let more = self.b.ins().select(up, m1, m2);
                let nof = self.b.ins().bxor_imm_s(of, 1);
                let more = self.b.ins().band(more, nof);
                self.branch(more, target as usize, pc + 1)?;
            }
            I::Call { func, args, dst } => self.call(pc, func, args, dst)?,
            I::CallBuiltin { builtin, args, dst } => self.builtin_window(builtin, args, dst)?,
            I::CallBuiltin1 { builtin, dst, src } => self.builtin1(builtin, dst, src)?,
            I::CallBuiltin2 { builtin, dst, a, b } => self.builtin2(builtin, dst, a, b)?,
            I::Switch { src, table } => {
                let Some(x) = self.op1(src, K::Int) else {
                    return Ok(());
                };
                let Some(tbl) = self.f.jump_tables.get(usize::from(table)) else {
                    self.force_deopt(pc);
                    return Ok(());
                };
                let n = tbl.len() as i64;
                let bad = self
                    .b
                    .ins()
                    .icmp_imm_s(IntCC::UnsignedGreaterThanOrEqual, x, n);
                self.guard(bad, pc);
                if tbl.is_empty() {
                    return Err("empty jump table".to_string());
                }
                let mut pending = Vec::new();
                let mut by_target: HashMap<u32, ir::Block> = HashMap::new();
                let mut calls = Vec::new();
                for &t in tbl.iter() {
                    let blk = match by_target.get(&t) {
                        Some(b) => *b,
                        None => {
                            let b = self.edge(t as usize, &mut pending)?;
                            by_target.insert(t, b);
                            b
                        }
                    };
                    calls.push(self.b.func.dfg.block_call(blk, NOARGS));
                }
                let def = calls[0];
                let jt = self.b.create_jump_table(JumpTableData::new(def, &calls));
                let idx = self.b.ins().ireduce(types::I32, x);
                self.b.ins().br_table(idx, jt);
                self.fill_pending(pending)?;
                self.dead = true;
            }
            I::Return { src } => self.ret(pc, Some(src))?,
            I::ReturnUnit => self.ret(pc, None)?,
            other => return Err(format!("no translation for {other:?}")),
        }
        Ok(())
    }

    // ---- container accesses in machine code ----
    //
    // Every pointer below is derived from a `Value` slot of the frame or
    // of the globals that holds a strong reference, and is checked before
    // it is followed: the slot's tag before its payload is used as an
    // address, the array's borrow flag and storage kind before its buffer,
    // the index against a length loaded with the array, the element's (or
    // field's) tag before its payload. A pointer is used either in the
    // instruction that loaded it or, through a guard fact (`Facts`), at a
    // later point that every path reaches from those checks without
    // anything that could reallocate, free, re-kind, borrow or share the
    // container: no helper or call runs in between, except at the joins
    // `fact_kills` and `Tr::facts_after_store_helper` name, whose helpers
    // are shown not to (a slow path that does more ends the facts before
    // it rejoins). See `docs/spark/jit.md`, invariants 9-13.

    /// The class a plan defines register `r` as.
    fn def_class(e: &analysis::Effect, r: Reg) -> R<Class> {
        e.defs
            .iter()
            .find_map(|&(x, d)| match d {
                analysis::Def::Plain(k) if x == r => Some(k),
                _ => None,
            })
            .ok_or_else(|| "inline plan without a plain result".to_string())
    }

    // ---- guard facts (see `Facts`) ----

    fn gen_of(&self, r: usize) -> u32 {
        self.gens.get(r).copied().unwrap_or(0)
    }

    fn arr_key(&self, src: ArrSrc) -> ArrKey {
        match src {
            ArrSrc::Reg(r) => ArrKey::Reg(r, self.gen_of(r)),
            ArrSrc::Global(g) => ArrKey::Global(g),
        }
    }

    /// The struct element `arr[idx]` as a fact key.
    fn elem_key(&self, src: ArrSrc, idx: Reg) -> ElemKey {
        let i = usize::from(idx);
        ElemKey::Index(self.arr_key(src), i, self.gen_of(i))
    }

    /// Whether a struct fact for `key` exists (its guards are skipped:
    /// counted in `fact_hits`).
    fn have_elem(&mut self, key: ElemKey) -> bool {
        let hit = self.elem_fact(key).is_some();
        self.fact_hits += usize::from(hit);
        hit
    }

    fn elem_fact(&self, key: ElemKey) -> Option<ElemFact> {
        self.facts.elems.iter().find(|f| f.key == key).copied()
    }

    /// Whether `src` names a slot that exists (a global index in range).
    fn arr_slot_valid(&self, src: ArrSrc) -> Option<()> {
        match src {
            ArrSrc::Reg(_) => Some(()),
            ArrSrc::Global(g) => (usize::from(g) < self.module.globals.len()).then_some(()),
        }
    }

    /// [`Self::load_array`] for the array at `src`, unless a fact already
    /// proves the same guards (same holder, same storage kind, writable
    /// if `write`); records the fact. `None` if `src` is not a valid
    /// global.
    fn fact_array(
        &mut self,
        l: &Layout,
        src: ArrSrc,
        kind: u8,
        write: bool,
        on: Fail,
    ) -> Option<(ir::Value, ir::Value)> {
        let key = self.arr_key(src);
        if let Some(f) = self
            .facts
            .arrs
            .iter()
            .find(|f| f.key == key && f.kind == kind && (f.write || !write))
        {
            self.fact_hits += 1;
            return Some((f.data, f.len));
        }
        let (p, off) = self.arr_slot(src)?;
        let (data, len) = self.load_array(l, p, off, kind, write, on);
        self.facts.arrs.retain(|f| f.key != key);
        self.facts.arrs.push(ArrFact {
            key,
            kind,
            write,
            data,
            len,
        });
        Some((data, len))
    }

    /// Checks that the slot at `p + off` holds a struct (`enums`: or an
    /// enum) and records it as fact `key` (no fields proven yet).
    fn struct_fact(
        &mut self,
        l: &Layout,
        key: ElemKey,
        p: ir::Value,
        off: i32,
        enums: bool,
        on: Fail,
    ) {
        let tag = self.load_tag(p, off);
        let is_struct = self
            .b
            .ins()
            .icmp_imm_s(IntCC::Equal, tag, i64::from(TAG_STRUCT));
        let items = if enums {
            let is_enum = self
                .b
                .ins()
                .icmp_imm_s(IntCC::Equal, tag, i64::from(TAG_ENUM));
            let ok = self.b.ins().bor(is_struct, is_enum);
            let bad = self.b.ins().bxor_imm_s(ok, 1);
            self.check(bad, on);
            let st = self.i64c(i64::from(l.st_fields));
            let en = self.i64c(i64::from(l.en_payload));
            self.b.ins().select(is_enum, en, st)
        } else {
            let bad = self.b.ins().bxor_imm_s(is_struct, 1);
            self.check(bad, on);
            self.i64c(i64::from(l.st_fields))
        };
        let addr = self.b.ins().load(types::I64, flags(), p, off + l.fat_addr);
        let nfields = self.b.ins().load(types::I64, flags(), p, off + l.fat_len);
        let items = self.b.ins().iadd(addr, items);
        self.facts.elems.retain(|f| f.key != key);
        self.facts.fields.retain(|f| f.key != key);
        self.facts.elems.push(ElemFact {
            key,
            items,
            nfields,
            addr,
            proven: 0,
            unique: false,
            enums,
            slot: (p, off),
        });
    }

    /// The address of field `field` of struct fact `key`, checking first
    /// (unless a fact proves it) that the struct has that field and, with
    /// `unique`, that nothing else references it. `None` without the fact.
    fn fact_field_addr(
        &mut self,
        key: ElemKey,
        field: usize,
        unique: bool,
        on: Fail,
    ) -> Option<ir::Value> {
        let mut f = self.elem_fact(key)?;
        if unique && f.enums {
            // Writes need a struct (then `items` is the struct's fields).
            let (p, off) = f.slot;
            let tag = self.load_tag(p, off);
            let bad = self
                .b
                .ins()
                .icmp_imm_s(IntCC::NotEqual, tag, i64::from(TAG_STRUCT));
            self.check(bad, on);
            if let Some(e) = self.facts.elems.iter_mut().find(|e| e.key == key) {
                e.enums = false;
            }
            f.enums = false;
        }
        let need_len = f.proven <= field;
        let need_unique = unique && !f.unique;
        if !need_len && !need_unique {
            self.fact_hits += 1;
        }
        // With a struct type known statically, all its fields at once
        // (a struct with fewer only fails earlier: the interpreter then
        // runs the access).
        let want = (field + 1).max(if f.enums { 0 } else { self.struct_hint() });
        if need_len || need_unique {
            let mut bad = None;
            if need_len {
                bad = Some(self.b.ins().icmp_imm_s(
                    IntCC::UnsignedLessThan,
                    f.nfields,
                    i64::try_from(want).unwrap_or(i64::MAX),
                ));
            }
            if need_unique {
                let l = *self.lay?;
                let s = self.b.ins().load(types::I64, flags(), f.addr, l.st_strong);
                let w = self.b.ins().load(types::I64, flags(), f.addr, l.st_weak);
                let bs = self.b.ins().icmp_imm_s(IntCC::NotEqual, s, l.unique_strong);
                let bw = self.b.ins().icmp_imm_s(IntCC::NotEqual, w, l.unique_weak);
                let shared = self.b.ins().bor(bs, bw);
                bad = Some(match bad {
                    Some(b) => self.b.ins().bor(b, shared),
                    None => shared,
                });
            }
            if let Some(bad) = bad {
                self.check(bad, on);
            }
            if let Some(e) = self.facts.elems.iter_mut().find(|e| e.key == key) {
                if need_len {
                    e.proven = e.proven.max(want);
                }
                if need_unique {
                    e.unique = true;
                }
            }
        }
        let items = self.elem_fact(key)?.items;
        Some(self.b.ins().iadd_imm_s(items, 24 * field as i64))
    }

    /// Loads field `field` (at `a`) of struct fact `key` as class `k`,
    /// checking its tag unless a fact proves it.
    fn fact_load_field(
        &mut self,
        key: ElemKey,
        a: ir::Value,
        field: usize,
        k: Class,
        on: Fail,
    ) -> Vec<ir::Value> {
        let known = self
            .facts
            .fields
            .iter()
            .any(|f| f.key == key && f.field == field && f.k == k);
        if known {
            return class_types(k)
                .iter()
                .enumerate()
                .map(|(i, t)| self.b.ins().load(*t, flags(), a, comp_offset(k, i)))
                .collect();
        }
        let v = self.load_value(a, k, on);
        self.facts
            .fields
            .retain(|f| !(f.key == key && f.field == field));
        self.facts.fields.push(FieldFact { key, field, k });
        v
    }

    /// Stores a plain value of class `k` into field `field` (at `a`) of
    /// struct fact `key`, checking first that the field holds no heap
    /// value unless a fact proves it holds a plain one. Afterwards the
    /// field holds class `k`; a fact about the same field of another
    /// struct survives only if it says the same class (the two may be the
    /// same struct).
    fn fact_store_field(
        &mut self,
        key: ElemKey,
        a: ir::Value,
        field: usize,
        k: Class,
        vals: &[ir::Value],
        on: Fail,
    ) {
        let known = self
            .facts
            .fields
            .iter()
            .find(|f| f.key == key && f.field == field)
            .map(|f| f.k);
        if known == Some(k) {
            // The tag already says class `k`: only the payload changes.
            for (i, v) in vals.iter().enumerate() {
                self.b.ins().store(flags(), *v, a, comp_offset(k, i));
            }
        } else if known.is_some() {
            store_value(self.b, k, vals, a, 0);
        } else {
            self.store_value_checked(a, k, vals, on);
        }
        self.facts
            .fields
            .retain(|f| !(f.field == field && (f.key == key || f.k != k)));
        self.facts.fields.push(FieldFact { key, field, k });
    }

    /// The facts that still hold after an inline store's slow path (its
    /// helper) rejoined the fast path: those established before the
    /// store, minus what the helper may have changed. A field store's
    /// helper (`set_index_field`, the `SetField` step) writes one value
    /// slot of a `Values` array (possibly replacing the element by a copy)
    /// or of a register (`reg`), and never reallocates, reshapes or
    /// borrows an array beyond its own call: array facts stay, element
    /// and field facts of arrays and of `reg` end. A whole-element store
    /// (`set_index`) may change an array's storage kind: nothing stays.
    fn facts_after_store_helper(before: Facts, field_store: bool, reg: Option<usize>) -> Facts {
        // What `analysis::fact_kills` says the helper may change.
        let instr = if field_store {
            Instr::SetIndexField {
                arr: 0,
                idx: 0,
                field: 0,
                src: 0,
            }
        } else {
            Instr::SetIndex {
                arr: 0,
                idx: 0,
                src: 0,
            }
        };
        let kills = analysis::fact_kills(&instr, Plan::Inline, false);
        if kills.all {
            return Facts::default();
        }
        let keep = |k: &ElemKey| match *k {
            ElemKey::Index(..) => !kills.elements,
            // The stored-to register is redefined (its facts move, see
            // `facts_at_store_join`).
            ElemKey::Reg(r, _) => Some(r) != reg,
        };
        Facts {
            arrs: before.arrs,
            elems: before.elems.into_iter().filter(|f| keep(&f.key)).collect(),
            fields: before.fields.into_iter().filter(|f| keep(&f.key)).collect(),
            ranges: before.ranges,
            no_critical: before.no_critical,
        }
    }

    /// The values a field store's join receives for the stored-to struct
    /// (`key`) and, for an element store, its array: `[items, nfields,
    /// addr, slot]` then `[data, len]`. On the fast path they come from
    /// the facts its guards made.
    fn store_fact_vals(&self, key: ElemKey, arr: Option<ArrKey>) -> Option<Vec<ir::Value>> {
        let f = self.elem_fact(key)?;
        let mut v = vec![f.items, f.nfields, f.addr, f.slot.0];
        if let Some(a) = arr {
            let af = self
                .facts
                .arrs
                .iter()
                .find(|x| x.key == a && x.kind == KIND_VALUES && x.write)?;
            v.extend([af.data, af.len]);
        }
        Some(v)
    }

    /// In a field store's slow path, after its helper returned: proves
    /// again what the fast path proved about the stored-to struct (and
    /// array), so that the join keeps those facts with these values
    /// ([`Self::store_fact_vals`]'s order). The helper (`set_index_field`,
    /// the `SetField` handler) returns only after a `try_borrow_mut` of
    /// the array, an in-bounds index into `Values` storage holding a
    /// struct with the field, and `StructValue::make_mut` (strong count 1,
    /// no weak references): these guards cannot fail after it; if one
    /// did, machine code is left after `pc` ([`Fail::After`]).
    #[allow(clippy::too_many_arguments)]
    fn reprove_store(
        &mut self,
        l: &Layout,
        pc: usize,
        asrc: Option<ArrSrc>,
        iv: Option<ir::Value>,
        reg: usize,
        proven: usize,
    ) -> Option<Vec<ir::Value>> {
        let on = Fail::After(pc);
        let (p, off, arr) = match (asrc, iv) {
            (Some(src), Some(iv)) => {
                let (p, off) = self.arr_slot(src)?;
                let (data, len) = self.load_array(l, p, off, KIND_VALUES, true, on);
                let slot = self.elem_addr(data, len, iv, i64::from(SLOT), on);
                (slot, 0, Some((data, len)))
            }
            _ => (self.basev, Self::slot_off(reg), None),
        };
        let tag = self.load_tag(p, off);
        let bad = self
            .b
            .ins()
            .icmp_imm_s(IntCC::NotEqual, tag, i64::from(TAG_STRUCT));
        self.check(bad, on);
        let addr = self.b.ins().load(types::I64, flags(), p, off + l.fat_addr);
        let nfields = self.b.ins().load(types::I64, flags(), p, off + l.fat_len);
        let short = self.b.ins().icmp_imm_s(
            IntCC::UnsignedLessThan,
            nfields,
            i64::try_from(proven).unwrap_or(i64::MAX),
        );
        let s = self.b.ins().load(types::I64, flags(), addr, l.st_strong);
        let w = self.b.ins().load(types::I64, flags(), addr, l.st_weak);
        let bs = self.b.ins().icmp_imm_s(IntCC::NotEqual, s, l.unique_strong);
        let bw = self.b.ins().icmp_imm_s(IntCC::NotEqual, w, l.unique_weak);
        let shared = self.b.ins().bor(bs, bw);
        let bad = self.b.ins().bor(short, shared);
        self.check(bad, on);
        let items = self.b.ins().iadd_imm_s(addr, i64::from(l.st_fields));
        // The slot of an element; a register's slot is `basev + off`.
        let slotp = if arr.is_some() { p } else { self.basev };
        let mut v = vec![items, nfields, addr, slotp];
        if let Some((data, len)) = arr {
            v.extend([data, len]);
        }
        Some(v)
    }

    /// At a field store's join: the facts after its helper
    /// ([`Self::facts_after_store_helper`]) plus the facts about the
    /// stored-to struct `key` (and array `arr`) that both paths proved,
    /// with the join's parameters as values. `fast` are the facts at the
    /// end of the fast path; `proven` the fields it proved.
    #[allow(clippy::too_many_arguments)]
    fn facts_at_store_join(
        &mut self,
        before: Facts,
        fast: &Facts,
        key: ElemKey,
        arr: Option<ArrKey>,
        reg: Option<usize>,
        params: &[ir::Value],
        proven: usize,
        off: i32,
    ) {
        let mut f = Self::facts_after_store_helper(before, true, reg);
        f.elems.retain(|e| e.key != key);
        f.fields.retain(|x| x.key != key);
        f.elems.push(ElemFact {
            key,
            items: params[0],
            nfields: params[1],
            addr: params[2],
            proven,
            unique: true,
            enums: false,
            slot: (params[3], off),
        });
        // The helper wrote the same field with the same class, and a copy
        // on write copies the other fields: what the fast path knows about
        // the struct's fields holds on both paths.
        // A register the helper redefined (its slot now holds the copy)
        // has a new generation: the facts move to it.
        let now = match key {
            ElemKey::Reg(r, _) => ElemKey::Reg(r, self.gen_of(r)),
            k @ ElemKey::Index(..) => k,
        };
        f.fields.extend(
            fast.fields
                .iter()
                .filter(|x| x.key == key)
                .map(|x| FieldFact { key: now, ..*x }),
        );
        if let Some(e) = f.elems.last_mut() {
            e.key = now;
        }
        if let Some(a) = arr {
            f.arrs.retain(|x| x.key != a);
            f.arrs.push(ArrFact {
                key: a,
                kind: KIND_VALUES,
                write: true,
                data: params[4],
                len: params[5],
            });
        }
        self.facts = f;
    }

    /// The base pointer and offset of an array operand's slot; `None` for a
    /// global index the module does not have.
    fn arr_slot(&mut self, src: ArrSrc) -> Option<(ir::Value, i32)> {
        match src {
            ArrSrc::Reg(r) => Some((self.basev, Self::slot_off(r))),
            ArrSrc::Global(g) => {
                if usize::from(g) >= self.module.globals.len() {
                    return None;
                }
                let gp = self
                    .b
                    .ins()
                    .load(types::I64, flags(), self.ctxv, OFF_GLOBALS);
                Some((gp, i32::from(g) * SLOT))
            }
        }
    }

    /// Checks that the slot at `p + off` holds an array that may be read
    /// (`write`: written) and stores elements of `kind`, and returns its
    /// data pointer and length.
    fn load_array(
        &mut self,
        l: &Layout,
        p: ir::Value,
        off: i32,
        kind: u8,
        write: bool,
        on: Fail,
    ) -> (ir::Value, ir::Value) {
        let tag = self.load_tag(p, off);
        let bad = self
            .b
            .ins()
            .icmp_imm_s(IntCC::NotEqual, tag, i64::from(TAG_ARRAY));
        self.check(bad, on);
        let inner = self.b.ins().load(types::I64, flags(), p, off + PAYLOAD);
        // Borrow flag: reads need no exclusive borrow (`try_borrow`),
        // writes no borrow at all (`try_borrow_mut`).
        let flag = self.b.ins().load(types::I64, flags(), inner, l.arr_flag);
        let bad_flag = if write {
            self.b.ins().icmp_imm_s(IntCC::NotEqual, flag, 0)
        } else {
            self.b.ins().icmp_imm_s(IntCC::SignedLessThan, flag, 0)
        };
        let k = self.b.ins().load(types::I8, flags(), inner, l.arr_tag);
        let bad_kind = self.b.ins().icmp_imm_s(IntCC::NotEqual, k, i64::from(kind));
        let bad = self.b.ins().bor(bad_flag, bad_kind);
        self.check(bad, on);
        let len = self.b.ins().load(types::I64, flags(), inner, l.arr_len);
        let data = self.b.ins().load(types::I64, flags(), inner, l.arr_data);
        (data, len)
    }

    /// `data + idx * size` after checking `idx < len` (unsigned, so a
    /// negative index fails too).
    fn elem_addr(
        &mut self,
        data: ir::Value,
        len: ir::Value,
        idx: ir::Value,
        size: i64,
        on: Fail,
    ) -> ir::Value {
        let oob = self
            .b
            .ins()
            .icmp(IntCC::UnsignedGreaterThanOrEqual, idx, len);
        self.check(oob, on);
        // `idx < len <= isize::MAX / size`: no overflow.
        let o = self.b.ins().imul_imm_s(idx, size);
        self.b.ins().iadd(data, o)
    }

    /// The field count the static type of the struct accessed at the
    /// current pc says it has (0: unknown).
    fn struct_hint(&self) -> usize {
        usize::from(self.an.struct_fields.get(self.pc).copied().unwrap_or(0))
    }

    /// Whether a range fact proves that register `idx` (as it is now)
    /// indexes the array at `src` in bounds; counted as a fact hit.
    fn in_range(&mut self, src: ArrSrc, idx: Reg) -> bool {
        let key = self.arr_key(src);
        let i = usize::from(idx);
        let g = self.gen_of(i);
        let hit = self
            .facts
            .ranges
            .iter()
            .any(|f| f.arr == key && f.idx == i && f.idx_gen == g);
        self.fact_hits += usize::from(hit);
        hit
    }

    /// `data + idx * size` for an index a range fact proved below the
    /// array's length (`idx < len <= isize::MAX / size`: no overflow).
    fn elem_addr_proven(&mut self, data: ir::Value, idx: ir::Value, size: i64) -> ir::Value {
        let o = self.b.ins().imul_imm_s(idx, size);
        self.b.ins().iadd(data, o)
    }

    /// Loads the plain value of class `k` from the `Value` at `a`, checking
    /// its tag.
    fn load_value(&mut self, a: ir::Value, k: Class, on: Fail) -> Vec<ir::Value> {
        let tag = self.load_tag(a, 0);
        let bad = self
            .b
            .ins()
            .icmp_imm_s(IntCC::NotEqual, tag, i64::from(class_tag(k)));
        self.check(bad, on);
        class_types(k)
            .iter()
            .enumerate()
            .map(|(i, t)| self.b.ins().load(*t, flags(), a, comp_offset(k, i)))
            .collect()
    }

    /// Overwrites the `Value` at `a` with a plain value, after checking that
    /// it holds no heap value (one would have to be dropped: the slow
    /// path's helper does that).
    fn store_value_checked(&mut self, a: ir::Value, k: Class, vals: &[ir::Value], on: Fail) {
        let tag = self.load_tag(a, 0);
        let heap = self.b.ins().icmp_imm_s(
            IntCC::UnsignedGreaterThanOrEqual,
            tag,
            i64::from(TAG_FIRST_HEAP),
        );
        self.check(heap, on);
        store_value(self.b, k, vals, a, 0);
    }

    /// Loads an unboxed array element of class `k` at `a`.
    fn load_raw(&mut self, a: ir::Value, k: Class) -> Vec<ir::Value> {
        class_types(k)
            .iter()
            .enumerate()
            .map(|(i, t)| self.b.ins().load(*t, flags(), a, raw_offset(k, i)))
            .collect()
    }

    /// Stores an unboxed array element of class `k` at `a`.
    fn store_raw(&mut self, a: ir::Value, k: Class, vals: &[ir::Value]) {
        for (i, v) in vals.iter().enumerate() {
            self.b.ins().store(flags(), *v, a, raw_offset(k, i));
        }
    }

    /// After a store that ends a write-back sequence (`end_critical!` in
    /// the interpreter): if one is open, closes it, raising its deferred
    /// fault past the instruction at `pc`.
    /// The guard facts survive: `jit_end_critical` touches no container
    /// (it clears the flag, and a deferred fault leaves machine code).
    fn end_critical_check(&mut self, pc: usize) {
        if self.facts.no_critical {
            // The pre-header found no sequence open, and nothing in the
            // loop opens one.
            self.fact_hits += 1;
            return;
        }
        let keep = self.facts.clone();
        let crit = self
            .b
            .ins()
            .load(types::I8, flags(), self.ctxv, OFF_CRITICAL);
        let (_, cont, anchored) = self.brif_cold(crit, &[], &[]);
        let rest = i64::from(self.an.charged_after[pc]) - 1;
        let f = self.fuel_val();
        let f = self.b.ins().iadd_imm_s(f, rest);
        let fi = self.i64c(self.fidx as i64);
        let pcv = self.i64c(pc as i64);
        let (ctxv, base) = (self.ctxv, self.basev);
        let sig = self.sig("step", &[types::I64; 5], &[types::I64]);
        let r = self.call_helper(sig, self.h.end_critical, &[ctxv, base, fi, pcv, f])[0];
        let neg = self.b.ins().icmp_imm_s(IntCC::SignedLessThan, r, 0);
        let fl = self.fail_blk;
        self.b.ins().brif(neg, fl, NOARGS, cont, NOARGS);
        self.b.seal_block(cont);
        self.continue_in(cont, keep);
        self.anchored = anchored;
    }

    /// A [`Plan::Inline`] instruction.
    #[allow(clippy::too_many_lines)]
    fn inline(&mut self, pc: usize, e: &analysis::Effect) -> R<()> {
        use Instr as I;
        let l = *self.lay.ok_or("inline plan without a container layout")?;
        // Operands read from memory: a register cached as a plain value
        // (only possible for code that is wrong anyway) is written back so
        // that the tag guards see what the interpreter would.
        for &(r, u) in &e.uses {
            if u == Use::Mem {
                self.flush(usize::from(r));
            }
        }
        let instr = self.f.code[pc];
        let exit = Fail::Exit(pc);
        match instr {
            I::GetIndex { dst, arr, idx } => {
                let k = Self::def_class(e, dst)?;
                self.get_elem(pc, &l, ArrSrc::Reg(usize::from(arr)), idx, None, dst, k);
            }
            I::GetIndexField {
                dst,
                arr,
                idx,
                field,
            } => {
                let k = Self::def_class(e, dst)?;
                let src = ArrSrc::Reg(usize::from(arr));
                self.get_elem(pc, &l, src, idx, Some(usize::from(field)), dst, k);
            }
            I::GetGlobalIndex { dst, glob, idx } => {
                let k = Self::def_class(e, dst)?;
                self.get_elem(pc, &l, ArrSrc::Global(glob), idx, None, dst, k);
            }
            I::GetGlobalIndexField {
                dst,
                glob,
                idx,
                field,
            } => {
                let k = Self::def_class(e, dst)?;
                let src = ArrSrc::Global(glob);
                self.get_elem(pc, &l, src, idx, Some(usize::from(field)), dst, k);
            }
            I::GetField { dst, src, field } => {
                let k = Self::def_class(e, dst)?;
                let r = usize::from(src);
                let key = ElemKey::Reg(r, self.gen_of(r));
                if !self.have_elem(key) {
                    let base = self.basev;
                    let enums = self.struct_hint() == 0;
                    self.struct_fact(&l, key, base, Self::slot_off(r), enums, exit);
                }
                let fi = usize::from(field);
                let a = self
                    .fact_field_addr(key, fi, false, exit)
                    .ok_or("struct fact")?;
                let vals = self.fact_load_field(key, a, fi, k, exit);
                self.def(usize::from(dst), k, &vals);
            }
            I::ForEach { base, target } => {
                // The element goes to the loop variable's slot (`Def::Mem`
                // in the plan); its class is the speculated one.
                let k = self
                    .an
                    .spec
                    .get(pc)
                    .copied()
                    .flatten()
                    .ok_or("inline loop without an element class")?;
                self.for_each(pc, &l, base, target as usize, k)?;
            }
            I::CallBuiltin1 { dst, src, .. } => {
                let base = self.basev;
                let off = Self::slot_off(usize::from(src));
                let tag = self.load_tag(base, off);
                let bad = self
                    .b
                    .ins()
                    .icmp_imm_s(IntCC::NotEqual, tag, i64::from(TAG_ARRAY));
                self.check(bad, exit);
                let inner = self.b.ins().load(types::I64, flags(), base, off + PAYLOAD);
                let flag = self.b.ins().load(types::I64, flags(), inner, l.arr_flag);
                let bad = self.b.ins().icmp_imm_s(IntCC::SignedLessThan, flag, 0);
                self.check(bad, exit);
                let len = self.b.ins().load(types::I64, flags(), inner, l.arr_len);
                self.def(usize::from(dst), Class::Int, &[len]);
            }
            I::GetTag { dst, src } => {
                let base = self.basev;
                let off = Self::slot_off(usize::from(src));
                let tag = self.load_tag(base, off);
                let bad = self
                    .b
                    .ins()
                    .icmp_imm_s(IntCC::NotEqual, tag, i64::from(TAG_ENUM));
                self.check(bad, exit);
                let addr = self
                    .b
                    .ins()
                    .load(types::I64, flags(), base, off + l.fat_addr);
                let t = self.b.ins().load(types::I32, flags(), addr, l.en_tag);
                let t = self.b.ins().uextend(types::I64, t);
                self.def(usize::from(dst), Class::Int, &[t]);
            }
            I::SetIndex { arr, idx, src }
            | I::SetIndexField { arr, idx, src, .. }
            | I::SetGlobalIndexField {
                glob: arr,
                idx,
                src,
                ..
            } => {
                let global = matches!(instr, I::SetGlobalIndexField { .. });
                let field = match instr {
                    I::SetIndexField { field, .. } | I::SetGlobalIndexField { field, .. } => {
                        Some(usize::from(field))
                    }
                    _ => None,
                };
                let asrc = if global {
                    ArrSrc::Global(arr)
                } else {
                    ArrSrc::Reg(usize::from(arr))
                };
                let k = e
                    .uses
                    .iter()
                    .find_map(|&(r, u)| match u {
                        Use::Plain(k) if r == src => Some(k),
                        _ => None,
                    })
                    .ok_or("inline store without a plain source")?;
                self.set_elem(pc, e, &l, asrc, idx, field, src, k)?;
            }
            I::SetField { dst, field, src } => {
                let k = e
                    .uses
                    .iter()
                    .find_map(|&(r, u)| match u {
                        Use::Plain(k) if r == src => Some(k),
                        _ => None,
                    })
                    .ok_or("inline store without a plain source")?;
                let Some(vals) = self.op(src, k) else {
                    return Ok(());
                };
                let before = self.facts.clone();
                let slow = self.slow_block(pc, e);
                let join = self.b.create_block();
                let on = Fail::Slow(slow);
                let r = usize::from(dst);
                let key = ElemKey::Reg(r, self.gen_of(r));
                if !self.have_elem(key) {
                    let base = self.basev;
                    self.struct_fact(&l, key, base, Self::slot_off(r), false, on);
                }
                let fi = usize::from(field);
                let a = self
                    .fact_field_addr(key, fi, true, on)
                    .ok_or("struct fact")?;
                self.fact_store_field(key, a, fi, k, &vals, on);
                let fast = self.facts.clone();
                let proven = self.elem_fact(key).ok_or("struct fact")?.proven;
                let fast_vals = self.store_fact_vals(key, None).ok_or("struct fact")?;
                let args: Vec<BlockArg> = fast_vals.iter().map(|v| BlockArg::from(*v)).collect();
                for _ in &args {
                    self.b.append_block_param(join, types::I64);
                }
                self.b.ins().jump(join, &args);
                // Slow path: the interpreter's handler (copy on write,
                // dropping the old field value, faults), then the struct's
                // facts proven again (`reprove_store`).
                self.enter_slow(slow);
                let saved = self.st.clone();
                self.flush(usize::from(src));
                self.step(pc, e)?;
                let vals = self
                    .reprove_store(&l, pc, None, None, r, proven)
                    .ok_or("struct slot")?;
                let args: Vec<BlockArg> = vals.iter().map(|v| BlockArg::from(*v)).collect();
                self.b.ins().jump(join, &args);
                self.st = saved;
                self.switch_to(join);
                let params = self.b.block_params(join).to_vec();
                let off = Self::slot_off(r);
                self.facts_at_store_join(before, &fast, key, None, Some(r), &params, proven, off);
            }
            other => return Err(format!("no inline translation for {other:?}")),
        }
        Ok(())
    }

    /// `dst = arr[idx]` (`field`: `.field` of that element), leaving
    /// machine code on anything but an in-bounds read of the expected
    /// class from an array that is not exclusively borrowed.
    #[allow(clippy::too_many_arguments)]
    fn get_elem(
        &mut self,
        pc: usize,
        l: &Layout,
        src: ArrSrc,
        idx: Reg,
        field: Option<usize>,
        dst: Reg,
        k: Class,
    ) {
        let Some(iv) = self.op1(idx, Class::Int) else {
            return;
        };
        let exit = Fail::Exit(pc);
        let vals = match field {
            None => {
                let Some((data, len)) = self.fact_array(l, src, raw_kind(k), false, exit) else {
                    self.force_deopt(pc);
                    return;
                };
                let a = if self.in_range(src, idx) {
                    self.elem_addr_proven(data, iv, raw_size(k))
                } else {
                    self.elem_addr(data, len, iv, raw_size(k), exit)
                };
                self.load_raw(a, k)
            }
            Some(fi) => {
                let key = self.elem_key(src, idx);
                if !self.have_elem(key) {
                    let Some((data, len)) = self.fact_array(l, src, KIND_VALUES, false, exit)
                    else {
                        self.force_deopt(pc);
                        return;
                    };
                    let slot = if self.in_range(src, idx) {
                        self.elem_addr_proven(data, iv, i64::from(SLOT))
                    } else {
                        self.elem_addr(data, len, iv, i64::from(SLOT), exit)
                    };
                    let enums = self.struct_hint() == 0;
                    self.struct_fact(l, key, slot, 0, enums, exit);
                }
                let Some(a) = self.fact_field_addr(key, fi, false, exit) else {
                    self.force_deopt(pc);
                    return;
                };
                self.fact_load_field(key, a, fi, k, exit)
            }
        };
        self.def(usize::from(dst), k, &vals);
    }

    /// `arr[idx] = src` (`field`: `arr[idx].field = src`) for a plain
    /// `src`, in place; anything else (a borrowed or generalized array, a
    /// shared struct to copy, a heap value to drop, an index out of bounds)
    /// takes the instruction's helper.
    #[allow(clippy::too_many_arguments)]
    fn set_elem(
        &mut self,
        pc: usize,
        e: &analysis::Effect,
        l: &Layout,
        asrc: ArrSrc,
        idx: Reg,
        field: Option<usize>,
        src: Reg,
        k: Class,
    ) -> R<()> {
        let Some(iv) = self.op1(idx, Class::Int) else {
            return Ok(());
        };
        let Some(vals) = self.op(src, k) else {
            return Ok(());
        };
        if self.arr_slot_valid(asrc).is_none() {
            self.force_deopt(pc);
            return Ok(());
        }
        if field.is_none() {
            // The array's kind and borrow state are proven by a fact:
            // only the index can fail, and an index out of bounds is a
            // fault, which the interpreter raises after an exit. No slow
            // path, so the store changes no fact (`fact_kills`, covered).
            let key = self.arr_key(asrc);
            let kind = raw_kind(k);
            if let Some(f) = self
                .facts
                .arrs
                .iter()
                .find(|f| f.key == key && f.kind == kind && f.write)
                .copied()
            {
                self.fact_hits += 1;
                let a = if self.in_range(asrc, idx) {
                    self.elem_addr_proven(f.data, iv, raw_size(k))
                } else {
                    self.elem_addr(f.data, f.len, iv, raw_size(k), Fail::Exit(pc))
                };
                self.store_raw(a, k, &vals);
                self.covered_store = true;
                self.end_critical_check(pc);
                return Ok(());
            }
        }
        let before = self.facts.clone();
        let slow = self.slow_block(pc, e);
        let join = self.b.create_block();
        let on = Fail::Slow(slow);
        match field {
            None => {
                let (data, len) = self
                    .fact_array(l, asrc, raw_kind(k), true, on)
                    .ok_or("array slot")?;
                let a = self.elem_addr(data, len, iv, raw_size(k), on);
                self.store_raw(a, k, &vals);
            }
            Some(fi) => {
                let key = self.elem_key(asrc, idx);
                let (data, len) = self
                    .fact_array(l, asrc, KIND_VALUES, true, on)
                    .ok_or("array slot")?;
                if !self.have_elem(key) {
                    let slot = if self.in_range(asrc, idx) {
                        self.elem_addr_proven(data, iv, i64::from(SLOT))
                    } else {
                        self.elem_addr(data, len, iv, i64::from(SLOT), on)
                    };
                    self.struct_fact(l, key, slot, 0, false, on);
                }
                let a = self
                    .fact_field_addr(key, fi, true, on)
                    .ok_or("struct fact")?;
                self.fact_store_field(key, a, fi, k, &vals, on);
            }
        }
        // A field store keeps its struct's and array's facts across the
        // slow path (`reprove_store`); the join receives their values.
        // An array fact from before the store holds after the helper too
        // (it does not change arrays): then the join needs no new one.
        let arr_before = {
            let a = self.arr_key(asrc);
            before
                .arrs
                .iter()
                .any(|f| f.key == a && f.kind == KIND_VALUES && f.write)
        };
        let keep = field.and_then(|_| {
            let key = self.elem_key(asrc, idx);
            let arr = (!arr_before).then(|| self.arr_key(asrc));
            let fast = self.facts.clone();
            let proven = self.elem_fact(key)?.proven;
            let vals = self.store_fact_vals(key, arr)?;
            Some((key, arr, fast, proven, vals))
        });
        let fast_args: Vec<BlockArg> = keep
            .as_ref()
            .map(|k| k.4.iter().map(|v| BlockArg::from(*v)).collect())
            .unwrap_or_default();
        for _ in &fast_args {
            self.b.append_block_param(join, types::I64);
        }
        self.b.ins().jump(join, &fast_args);
        // Slow path: the instruction's helper, with the source in memory.
        self.enter_slow(slow);
        let saved = self.st.clone();
        self.flush(usize::from(src));
        if !self.lean(pc, e)? {
            return Err("no helper for an inline store".to_string());
        }
        if let Some((_, arr, _, proven, fast_vals)) = &keep {
            let mut vals = self
                .reprove_store(l, pc, Some(asrc), Some(iv), 0, *proven)
                .ok_or("array slot")?;
            if arr.is_none() {
                vals.truncate(fast_vals.len());
            }
            let args: Vec<BlockArg> = vals.iter().map(|v| BlockArg::from(*v)).collect();
            self.b.ins().jump(join, &args);
        } else {
            self.b.ins().jump(join, NOARGS);
        }
        self.st = saved;
        self.switch_to(join);
        match keep {
            Some((key, arr, fast, proven, _)) => {
                let params = self.b.block_params(join).to_vec();
                self.facts_at_store_join(before, &fast, key, arr, None, &params, proven, 0);
            }
            None => {
                self.facts = Self::facts_after_store_helper(before, field.is_some(), None);
            }
        }
        // The helper closes a write-back sequence itself; the fast path
        // does it here (a no-op after the helper).
        self.end_critical_check(pc);
        Ok(())
    }

    /// One step of `for x in arr` with the index in a machine register:
    /// the element is stored into the loop variable's slot like the
    /// interpreter does (dropping what it held), and nothing changes when
    /// the loop ends.
    fn for_each(&mut self, pc: usize, l: &Layout, base: Reg, target: usize, k: Class) -> R<()> {
        let Some(iv) = self.op1(base.wrapping_add(1), Class::Int) else {
            return Ok(());
        };
        let var = usize::from(base) + 2;
        // The variable's slot must be current: on the loop's exit edge it
        // is left as it is, and the state there says it lives in memory.
        self.flush(var);
        let exit = Fail::Exit(pc);
        let b0 = self.basev;
        let off = Self::slot_off(usize::from(base));
        // The length is where the layout probe found it for every storage
        // kind (`layout.rs` probes all of them), so the end of the loop is
        // decided before the kind is checked: an empty array that has no
        // typed storage yet (`[]`) ends the loop natively instead of
        // leaving machine code at every visit.
        let tag = self.load_tag(b0, off);
        let bad = self
            .b
            .ins()
            .icmp_imm_s(IntCC::NotEqual, tag, i64::from(TAG_ARRAY));
        self.check(bad, exit);
        let inner = self.b.ins().load(types::I64, flags(), b0, off + PAYLOAD);
        let flag = self.b.ins().load(types::I64, flags(), inner, l.arr_flag);
        let bad = self.b.ins().icmp_imm_s(IntCC::SignedLessThan, flag, 0);
        self.check(bad, exit);
        let len = self.b.ins().load(types::I64, flags(), inner, l.arr_len);
        // A negative index is a huge unsigned one: the loop ends, as in
        // the interpreter (`usize::try_from` fails there).
        let done = self
            .b
            .ins()
            .icmp(IntCC::UnsignedGreaterThanOrEqual, iv, len);
        let load = self.b.create_block();
        let fin = self.b.create_block();
        let merge = self.b.create_block();
        let taken = self.b.append_block_param(merge, types::I8);
        let nidx = self.b.append_block_param(merge, types::I64);
        self.b.ins().brif(done, fin, NOARGS, load, NOARGS);
        self.switch_to(load);
        let kind = self.b.ins().load(types::I8, flags(), inner, l.arr_tag);
        let bad = self
            .b
            .ins()
            .icmp_imm_s(IntCC::NotEqual, kind, i64::from(raw_kind(k)));
        self.check(bad, exit);
        let data = self.b.ins().load(types::I64, flags(), inner, l.arr_data);
        let o = self.b.ins().imul_imm_s(iv, raw_size(k));
        let a = self.b.ins().iadd(data, o);
        let vals = self.load_raw(a, k);
        let vo = Self::slot_off(var);
        let st = self.st[var];
        if st.k.is_none() && st.heap {
            self.drop_check_at(b0, vo, false);
        }
        store_value(self.b, k, &vals, b0, vo);
        let n = self.b.ins().iadd_imm_s(iv, 1);
        let one = self.b.ins().iconst(types::I8, 1);
        self.b
            .ins()
            .jump(merge, &[BlockArg::from(one), BlockArg::from(n)]);
        self.switch_to(fin);
        let zero = self.b.ins().iconst(types::I8, 0);
        self.b
            .ins()
            .jump(merge, &[BlockArg::from(zero), BlockArg::from(iv)]);
        self.switch_to(merge);
        self.def(usize::from(base) + 1, Class::Int, &[nidx]);
        self.def_mem(var);
        // Loaded: the body (next pc); done: the loop's end.
        self.branch(taken, pc + 1, target)
    }

    /// The index operand of an element access: `(value, by_value)`.
    fn index_arg(&mut self, idx: Reg) -> (ir::Value, ir::Value) {
        let r = usize::from(idx);
        if self.st[r].k == Some(Class::Int) {
            let v = self.read_var(r, Class::Int)[0];
            (v, self.i64c(1))
        } else {
            self.flush(r);
            (self.i64c(i64::from(idx)), self.i64c(0))
        }
    }

    /// Leaves with the fault a lean helper recorded if `r < 0`. `fuel`:
    /// the remaining budget to report (`None`: the helper stored it).
    fn check_fault(&mut self, r: ir::Value, pc: usize, fuel: Option<i64>) {
        let neg = self.b.ins().icmp_imm_s(IntCC::SignedLessThan, r, 0);
        let (_, ok, anchored) = self.brif_cold(neg, &[], &[]);
        let ctxv = self.ctxv;
        if let Some(rest) = fuel {
            let f = self.fuel_val();
            let f = self.b.ins().iadd_imm_s(f, rest);
            self.b.ins().store(flags(), f, ctxv, OFF_EXIT_FUEL);
        }
        let pc32 = self.b.ins().iconst(types::I32, pc as i64 + 1);
        self.b.ins().store(flags(), pc32, ctxv, OFF_EXIT_PC);
        let kind = self.b.ins().iconst(types::I32, i64::from(ctx::EXIT_FAULT));
        self.b.ins().store(flags(), kind, ctxv, OFF_EXIT_KIND);
        let base = self.basev;
        self.b.ins().store(flags(), base, ctxv, OFF_EXIT_BASE);
        let fi = self.b.ins().iconst(types::I32, self.fidx as i64);
        self.b.ins().store(flags(), fi, ctxv, OFF_EXIT_FUNC);
        let fl = self.fail_blk;
        self.b.ins().jump(fl, NOARGS);
        // A straight-line continuation: sealed (see `recompute_size`),
        // with what the hot path computed before it.
        self.b.seal_block(ok);
        self.switch_to(ok);
        self.anchored = anchored;
    }

    /// The hottest heap instructions, through their lean helpers; `false`
    /// if `instr` is not one of them.
    fn lean(&mut self, pc: usize, e: &analysis::Effect) -> R<bool> {
        use Instr as I;
        let instr = self.f.code[pc];
        if !analysis::has_lean_helper(&instr) {
            return Ok(false);
        }
        for &(r, u) in &e.uses {
            if u == Use::Mem {
                self.flush(usize::from(r));
            }
        }
        let i64t = types::I64;
        let (ctxv, base) = (self.ctxv, self.basev);
        let rest = i64::from(self.an.charged_after[pc]) - 1;
        let c = |t: &mut Self, v: i64| t.i64c(v);
        let mut metered = false;
        // The helper's result is the instruction's plain result (`MapHas`,
        // `MapRemove`) or its branch decision (`ForMap`).
        let mut plain_result = None;
        let mut branch_to = None;
        if matches!(
            instr,
            I::GetMap { .. }
                | I::MapGetOr { .. }
                | I::MapHas { .. }
                | I::MapRemove { .. }
                | I::SetMap { .. }
                | I::ForMap { .. }
        ) {
            self.map_helpers += 1;
        }
        let r = match instr {
            I::GetMap { dst, map, key } | I::MapGetOr { dst, map, key } => {
                let default = i64::from(matches!(instr, I::MapGetOr { .. }));
                let a = [
                    ctxv,
                    base,
                    c(self, i64::from(dst)),
                    c(self, i64::from(map)),
                    c(self, i64::from(key)),
                    c(self, default),
                ];
                let sig = self.sig("map_get", &[i64t; 6], &[i64t]);
                self.call_helper(sig, self.h.map_get, &a)[0]
            }
            I::MapHas { dst, map, key } | I::MapRemove { dst, map, key } => {
                let remove = i64::from(matches!(instr, I::MapRemove { .. }));
                let a = [
                    ctxv,
                    base,
                    c(self, i64::from(map)),
                    c(self, i64::from(key)),
                    c(self, remove),
                ];
                let sig = self.sig("map_has", &[i64t; 5], &[i64t]);
                plain_result = Some(dst);
                self.call_helper(sig, self.h.map_has, &a)[0]
            }
            I::SetMap { map, key, src } => {
                let f = self.fuel_val();
                let fin = self.b.ins().iadd_imm_s(f, rest);
                let a = [
                    ctxv,
                    base,
                    c(self, i64::from(map)),
                    c(self, i64::from(key)),
                    c(self, i64::from(src)),
                    fin,
                ];
                let sig = self.sig("set_map", &[i64t; 6], &[i64t]);
                metered = true;
                self.call_helper(sig, self.h.set_map, &a)[0]
            }
            I::NewStruct {
                dst,
                start,
                ty: what,
            }
            | I::NewVariant {
                dst,
                start,
                ctor: what,
            }
            | I::NewArray {
                dst,
                start,
                count: what,
            } => {
                let kind = match instr {
                    I::NewStruct { .. } => super::helpers::NEW_STRUCT,
                    I::NewVariant { .. } => super::helpers::NEW_VARIANT,
                    _ => super::helpers::NEW_ARRAY,
                };
                let f = self.fuel_val();
                let fin = self.b.ins().iadd_imm_s(f, rest);
                let a = [
                    ctxv,
                    base,
                    c(self, kind),
                    c(self, i64::from(dst)),
                    c(self, i64::from(start)),
                    c(self, i64::from(what)),
                    fin,
                ];
                let sig = self.sig("new_value", &[i64t; 7], &[i64t]);
                metered = true;
                self.alloc_helpers += 1;
                self.call_helper(sig, self.h.new_value, &a)[0]
            }
            I::ArrayPush { arr, src, take } => {
                let f = self.fuel_val();
                let fin = self.b.ins().iadd_imm_s(f, rest);
                let a = [
                    ctxv,
                    base,
                    c(self, i64::from(arr)),
                    c(self, i64::from(src)),
                    c(self, i64::from(take)),
                    fin,
                ];
                let sig = self.sig("array_push", &[i64t; 6], &[i64t]);
                metered = true;
                self.alloc_helpers += 1;
                self.call_helper(sig, self.h.push, &a)[0]
            }
            I::CallBuiltin1 {
                builtin: Builtin::ArrayPop,
                dst,
                src,
            } => {
                let a = [ctxv, base, c(self, i64::from(dst)), c(self, i64::from(src))];
                let sig = self.sig("array_pop", &[i64t; 4], &[i64t]);
                self.alloc_helpers += 1;
                self.call_helper(sig, self.h.pop, &a)[0]
            }
            I::Move { dst, src } => {
                let a = [ctxv, base, c(self, i64::from(dst)), c(self, i64::from(src))];
                let sig = self.sig("move_value", &[i64t; 4], &[i64t]);
                self.move_helpers += 1;
                self.call_helper(sig, self.h.move_value, &a)[0]
            }
            I::ForMap { base: b, target } => {
                let a = [ctxv, base, c(self, i64::from(b))];
                let sig = self.sig("for_map", &[i64t; 3], &[i64t]);
                branch_to = Some(target);
                self.call_helper(sig, self.h.for_map, &a)[0]
            }
            I::GetField { dst, src, field } => {
                let a = [
                    ctxv,
                    base,
                    c(self, i64::from(dst)),
                    c(self, i64::from(src)),
                    c(self, i64::from(field)),
                ];
                let sig = self.sig("get_field", &[i64t; 5], &[i64t]);
                self.call_helper(sig, self.h.get_field, &a)[0]
            }
            I::GetIndex { dst, arr, idx }
            | I::GetIndexField { dst, arr, idx, .. }
            | I::GetGlobalIndex {
                dst,
                glob: arr,
                idx,
            }
            | I::GetGlobalIndexField {
                dst,
                glob: arr,
                idx,
                ..
            } => {
                let global = matches!(
                    instr,
                    I::GetGlobalIndex { .. } | I::GetGlobalIndexField { .. }
                );
                let field = match instr {
                    I::GetIndexField { field, .. } | I::GetGlobalIndexField { field, .. } => {
                        i64::from(field)
                    }
                    _ => -1,
                };
                let (iv, byv) = self.index_arg(idx);
                let (arr_r, glob) = if global {
                    (-1, i64::from(arr))
                } else {
                    (i64::from(arr), -1)
                };
                let a = [
                    ctxv,
                    base,
                    c(self, i64::from(dst)),
                    c(self, arr_r),
                    c(self, glob),
                    iv,
                    byv,
                    c(self, field),
                ];
                let sig = self.sig("get_index", &[i64t; 8], &[i64t]);
                self.call_helper(sig, self.h.get_index, &a)[0]
            }
            I::SetIndex { arr, idx, src } => {
                let (iv, byv) = self.index_arg(idx);
                let a = [
                    ctxv,
                    base,
                    c(self, i64::from(arr)),
                    iv,
                    byv,
                    c(self, i64::from(src)),
                ];
                let sig = self.sig("set_index", &[i64t; 6], &[i64t]);
                self.call_helper(sig, self.h.set_index, &a)[0]
            }
            I::SetIndexField {
                arr,
                idx,
                field,
                src,
            }
            | I::SetGlobalIndexField {
                glob: arr,
                idx,
                field,
                src,
            } => {
                let global = matches!(instr, I::SetGlobalIndexField { .. });
                let (iv, byv) = self.index_arg(idx);
                let (arr_r, glob) = if global {
                    (-1, i64::from(arr))
                } else {
                    (i64::from(arr), -1)
                };
                let f = self.fuel_val();
                let fin = self.b.ins().iadd_imm_s(f, rest);
                let a = [
                    ctxv,
                    base,
                    c(self, arr_r),
                    c(self, glob),
                    iv,
                    byv,
                    c(self, i64::from(field)),
                    c(self, i64::from(src)),
                    fin,
                ];
                let sig = self.sig("set_index_field", &[i64t; 9], &[i64t]);
                metered = true;
                self.call_helper(sig, self.h.set_index_field, &a)[0]
            }
            I::CallHost { import, args, dst } => {
                for r in usize::from(args)..self.an.nregs {
                    self.flush(r);
                }
                let a = [
                    ctxv,
                    base,
                    c(self, i64::from(import)),
                    c(self, i64::from(args)),
                    c(self, i64::from(dst)),
                ];
                let sig = self.sig("call_host", &[i64t; 5], &[i64t]);
                self.call_helper(sig, self.h.call_host, &a)[0]
            }
            _ => return Ok(false),
        };
        if metered {
            self.check_fault(r, pc, None);
            let nf = self.b.ins().iadd_imm_s(r, -rest);
            self.set_fuel(nf);
        } else {
            self.check_fault(r, pc, Some(rest));
        }
        if let Some(dst) = plain_result {
            let v = self.b.ins().ireduce(types::I8, r);
            self.def(usize::from(dst), Class::Bool, &[v]);
            return Ok(true);
        }
        for &(r, _) in &e.defs {
            self.def_mem(usize::from(r));
        }
        self.cover_after(pc);
        if let Some(target) = branch_to {
            self.branch(r, target as usize, pc + 1)?;
        }
        Ok(true)
    }

    /// After a helper at `pc` whose successor is not a fuel check point
    /// (`Analysis::fuel_after`): leaves before `pc + 1`, with the fuel as
    /// it is, unless it still covers every charge up to the next check
    /// point; the helper may have spent more than its segment charged.
    fn cover_after(&mut self, pc: usize) {
        let need = self.an.fuel_after.get(pc).copied().unwrap_or(0);
        if need == 0 {
            return;
        }
        // `pc` ends its segment, so nothing past it is charged yet.
        let f = self.fuel_val();
        let short = self
            .b
            .ins()
            .icmp_imm_s(IntCC::SignedLessThan, f, i64::from(need));
        let saved = self.raw_fuel.replace(f);
        self.guard_soft(short, pc + 1, ctx::SOFT_LIMIT);
        self.raw_fuel = saved;
    }

    fn jint(&mut self, a: Reg, b: Reg, target: u16, cc: IntCC) -> R<()> {
        let Some(x) = self.op1(a, Class::Int) else {
            return Ok(());
        };
        let Some(y) = self.op1(b, Class::Int) else {
            return Ok(());
        };
        let holds = self.b.ins().icmp(cc, x, y);
        let pc = self.pc;
        self.branch(holds, pc + 1, usize::from(target))
    }

    fn jimm(&mut self, a: Reg, imm: i16, target: u16, cc: IntCC) -> R<()> {
        let Some(x) = self.op1(a, Class::Int) else {
            return Ok(());
        };
        let holds = self.b.ins().icmp_imm_s(cc, x, i64::from(imm));
        let pc = self.pc;
        self.branch(holds, pc + 1, usize::from(target))
    }

    fn jfloat(&mut self, a: Reg, b: Reg, target: u16, cc: FloatCC, when: bool) -> R<()> {
        let Some(x) = self.op1(a, Class::Float) else {
            return Ok(());
        };
        let Some(y) = self.op1(b, Class::Float) else {
            return Ok(());
        };
        let holds = self.b.ins().fcmp(cc, x, y);
        let pc = self.pc;
        if when {
            self.branch(holds, usize::from(target), pc + 1)
        } else {
            self.branch(holds, pc + 1, usize::from(target))
        }
    }

    fn jfk(&mut self, a: Reg, k: u16, target: u16, cc: FloatCC, when: bool) -> R<()> {
        let Some(x) = self.op1(a, Class::Float) else {
            return Ok(());
        };
        let Some(c) = self.fconst(k) else {
            return Ok(());
        };
        let y = self.b.ins().f64const(c);
        let holds = self.b.ins().fcmp(cc, x, y);
        let pc = self.pc;
        if when {
            self.branch(holds, usize::from(target), pc + 1)
        } else {
            self.branch(holds, pc + 1, usize::from(target))
        }
    }

    fn const_vals(&mut self, c: &Value) -> Option<(Class, Vec<ir::Value>)> {
        Some(match c {
            Value::Bool(x) => (
                Class::Bool,
                vec![self.b.ins().iconst(types::I8, i64::from(*x))],
            ),
            Value::Int(x) => (Class::Int, vec![self.i64c(*x)]),
            Value::Entity(x) => (Class::Entity, vec![self.i64c(*x as i64)]),
            Value::Float(x) => (Class::Float, vec![self.b.ins().f64const(*x)]),
            Value::Vec2(v) => (
                Class::Vec2,
                vec![self.b.ins().f32const(v.x), self.b.ins().f32const(v.y)],
            ),
            Value::Vec3(v) => (
                Class::Vec3,
                vec![
                    self.b.ins().f32const(v.x),
                    self.b.ins().f32const(v.y),
                    self.b.ins().f32const(v.z),
                ],
            ),
            Value::Quat(q) => (
                Class::Quat,
                vec![
                    self.b.ins().f32const(q.x),
                    self.b.ins().f32const(q.y),
                    self.b.ins().f32const(q.z),
                    self.b.ins().f32const(q.w),
                ],
            ),
            _ => return None,
        })
    }

    fn global_class(&self, idx: u16) -> Option<Class> {
        self.module
            .globals
            .get(usize::from(idx))
            .and_then(|g| Class::of(&g.ty))
    }

    fn builtin1(&mut self, bi: Builtin, dst: Reg, src: Reg) -> R<()> {
        use Builtin as B;
        let (ka, kr) = analysis::inline1(bi).ok_or("builtin plan")?;
        let Some(x) = self.op(src, ka) else {
            return Ok(());
        };
        let v = match bi {
            B::Vec2Normalized | B::Vec3Normalized => {
                // `glam`'s `normalize_or_zero`: `x * (1 / length)` if that
                // reciprocal is finite and positive, else zero.
                let d = self.dot(&x, &x);
                let s = self.b.ins().sqrt(d);
                let one = self.b.ins().f32const(1.0);
                let rcp = self.b.ins().fdiv(one, s);
                let a = self.b.ins().fabs(rcp);
                let inf = self.b.ins().f32const(f32::INFINITY);
                let finite = self.b.ins().fcmp(FloatCC::LessThan, a, inf);
                let zero = self.b.ins().f32const(0.0);
                let pos = self.b.ins().fcmp(FloatCC::GreaterThan, rcp, zero);
                let ok = self.b.ins().band(finite, pos);
                let out: Vec<ir::Value> = x
                    .iter()
                    .map(|&c| {
                        let m = self.b.ins().fmul(c, rcp);
                        self.b.ins().select(ok, m, zero)
                    })
                    .collect();
                self.def(usize::from(dst), kr, &out);
                return Ok(());
            }
            B::Sqrt => self.b.ins().sqrt(x[0]),
            B::AbsFloat => self.b.ins().fabs(x[0]),
            B::Floor => self.b.ins().floor(x[0]),
            B::Ceil => self.b.ins().ceil(x[0]),
            B::AbsInt => self.b.ins().iabs(x[0]),
            B::FloatToInt => self.b.ins().fcvt_to_sint_sat(types::I64, x[0]),
            B::BoolToInt => self.b.ins().uextend(types::I64, x[0]),
            B::BoolToFloat => {
                let one = self.b.ins().f64const(1.0);
                let zero = self.b.ins().f64const(0.0);
                self.b.ins().select(x[0], one, zero)
            }
            B::Vec2Length | B::Vec3Length => {
                let d = self.dot(&x, &x);
                let s = self.b.ins().sqrt(d);
                self.b.ins().fpromote(types::F64, s)
            }
            B::Vec2LengthSq | B::Vec3LengthSq => {
                let d = self.dot(&x, &x);
                self.b.ins().fpromote(types::F64, d)
            }
            b => {
                let addr = super::helpers::math1(b).ok_or("builtin plan")?;
                let sig = self.sig("math1", &[types::F64], &[types::F64]);
                self.call_pure(sig, addr, &[x[0]])[0]
            }
        };
        self.def(usize::from(dst), kr, &[v]);
        Ok(())
    }

    fn builtin2(&mut self, bi: Builtin, dst: Reg, a: Reg, b: Reg) -> R<()> {
        use Builtin as B;
        let (ka, kb, kr) = analysis::inline2(bi).ok_or("builtin plan")?;
        let Some(x) = self.op(a, ka) else {
            return Ok(());
        };
        let Some(y) = self.op(b, kb) else {
            return Ok(());
        };
        let out = match bi {
            B::MinInt => vec![self.b.ins().smin(x[0], y[0])],
            B::MaxInt => vec![self.b.ins().smax(x[0], y[0])],
            B::Vec2New => vec![
                self.b.ins().fdemote(types::F32, x[0]),
                self.b.ins().fdemote(types::F32, y[0]),
            ],
            B::Vec2Dot | B::Vec3Dot => {
                let d = self.dot(&x, &y);
                vec![self.b.ins().fpromote(types::F64, d)]
            }
            B::Vec2Distance | B::Vec3Distance => {
                // `(a - b).length()`.
                let d: Vec<ir::Value> = x
                    .iter()
                    .zip(&y)
                    .map(|(&a, &b)| self.b.ins().fsub(a, b))
                    .collect();
                let l = self.dot(&d, &d);
                let s = self.b.ins().sqrt(l);
                vec![self.b.ins().fpromote(types::F64, s)]
            }
            B::Vec3Cross => {
                // As `glam`: `a.y b.z - b.y a.z`, `a.z b.x - b.z a.x`,
                // `a.x b.y - b.x a.y`.
                let mut out = Vec::with_capacity(3);
                for (i, j) in [(1, 2), (2, 0), (0, 1)] {
                    let p = self.b.ins().fmul(x[i], y[j]);
                    let q = self.b.ins().fmul(y[i], x[j]);
                    out.push(self.b.ins().fsub(p, q));
                }
                out
            }
            b => {
                let addr = super::helpers::math2(b).ok_or("builtin plan")?;
                let sig = self.sig("math2", &[types::F64, types::F64], &[types::F64]);
                // A float function of two floats: touches no memory.
                vec![self.call_pure(sig, addr, &[x[0], y[0]])[0]]
            }
        };
        self.def(usize::from(dst), kr, &out);
        Ok(())
    }

    fn builtin_window(&mut self, bi: Builtin, args: Reg, dst: Reg) -> R<()> {
        use Builtin as B;
        let (ks, kr) = analysis::inline_window(bi).ok_or("builtin plan")?;
        let mut vs = Vec::new();
        for (i, k) in ks.iter().enumerate() {
            let Some(v) = self.op(args + i as Reg, *k) else {
                return Ok(());
            };
            vs.push(v);
        }
        let xs: Vec<ir::Value> = vs.iter().map(|v| v[0]).collect();
        let out = match bi {
            B::Vec2Lerp | B::Vec3Lerp => {
                // As `glam`: `a * (1 - s) + b * s`, `s` the `f32` of `t`.
                let s = self.b.ins().fdemote(types::F32, xs[2]);
                let one = self.b.ins().f32const(1.0);
                let r = self.b.ins().fsub(one, s);
                vs[0]
                    .iter()
                    .zip(&vs[1])
                    .map(|(&a, &b)| {
                        let p = self.b.ins().fmul(a, r);
                        let q = self.b.ins().fmul(b, s);
                        self.b.ins().fadd(p, q)
                    })
                    .collect()
            }
            B::Vec3New => xs
                .iter()
                .map(|x| self.b.ins().fdemote(types::F32, *x))
                .collect(),
            B::ClampInt => {
                let (x, lo, hi) = (xs[0], xs[1], xs[2]);
                let below = self.b.ins().icmp(IntCC::SignedLessThan, x, lo);
                let above = self.b.ins().icmp(IntCC::SignedGreaterThan, x, hi);
                let inner = self.b.ins().select(above, hi, x);
                vec![self.b.ins().select(below, lo, inner)]
            }
            B::ClampFloat => {
                let (x, lo, hi) = (xs[0], xs[1], xs[2]);
                let below = self.b.ins().fcmp(FloatCC::LessThan, x, lo);
                let above = self.b.ins().fcmp(FloatCC::GreaterThan, x, hi);
                let inner = self.b.ins().select(above, hi, x);
                vec![self.b.ins().select(below, lo, inner)]
            }
            B::Lerp => {
                let (a, b, t) = (xs[0], xs[1], xs[2]);
                let d = self.b.ins().fsub(b, a);
                let m = self.b.ins().fmul(d, t);
                vec![self.b.ins().fadd(a, m)]
            }
            _ => return Err("builtin plan".to_string()),
        };
        self.def(usize::from(dst), kr, &out);
        Ok(())
    }

    /// A script call: native through the code table.
    #[allow(clippy::too_many_lines)]
    /// The fuel check point right after the call at `pc`, if there is one
    /// the call can test together with its result (see [`Self::call`]):
    /// the fuel the check needs, or 0.
    fn fuel_check_after(&self, pc: usize) -> i64 {
        let next = pc + 1;
        let same_block = self.an.block_of.get(next) == self.an.block_of.get(pc);
        if same_block && self.an.seg_start.get(next) == Some(&true) {
            i64::from(self.an.fuel_check[next])
        } else {
            0
        }
    }

    /// The register states after a call that returned normally:
    /// everything from `args` on is garbage in memory; whether it may hold
    /// a heap value is what it was before the call if the callee leaves
    /// no heap value behind (`heap_free`, with `pre` the flags before the
    /// call), and unknown otherwise. Then the result: `res` (plain values
    /// in machine registers) or in memory.
    fn after_call(
        &mut self,
        args: Reg,
        dst: Reg,
        ret_k: Option<Class>,
        res: Option<&[ir::Value]>,
        heap_free: Option<&[bool]>,
    ) {
        for r in usize::from(args)..self.an.nregs {
            self.def_mem(r);
            if let Some(pre) = heap_free {
                let h = pre.get(r - usize::from(args)).copied().unwrap_or(true);
                self.st.set_heap(r, h);
            }
        }
        match (ret_k, res) {
            (Some(k), Some(v)) => self.def(usize::from(dst), k, v),
            _ => self.def_mem(usize::from(dst)),
        }
    }

    #[allow(clippy::too_many_lines)]
    fn call(&mut self, pc: usize, func: u16, args: Reg, dst: Reg) -> R<()> {
        let callee = self
            .module
            .functions
            .get(usize::from(func))
            .ok_or("invalid call")?;
        // The depth budget bounds the register window only if a call moves
        // it by at most the largest frame (see `jit::enter`). A call
        // without arguments may put its window just past the last
        // register (`args == num_regs`).
        if u32::from(args) > self.f.num_regs || usize::from(dst) >= self.an.nregs {
            return Err("call window outside the frame".to_string());
        }
        let mut argv = Vec::new();
        for (i, ty) in callee.params.iter().enumerate() {
            let r = args + i as Reg;
            match Class::of(ty) {
                Some(k) => {
                    let Some(v) = self.op(r, k) else {
                        return Ok(());
                    };
                    argv.extend(v);
                }
                None => self.flush(usize::from(r)),
            }
        }
        // What the unwind path below writes back is bounded like a side
        // exit (registers live after the call are live before it, except
        // `dst`).
        self.limit_dirty(pc);
        // One budget covers the call depth, the register window and the
        // native stack (see `jit::enter`): anything the interpreter would
        // refuse (or have to grow the stacks for) is left to it.
        let no_depth = self
            .b
            .ins()
            .icmp_imm_s(IntCC::SignedLessThanOrEqual, self.depthv, 0);
        self.guard_soft(no_depth, pc, ctx::SOFT_LIMIT);

        let cbase = self
            .b
            .ins()
            .iadd_imm_s(self.basev, i64::from(args) * i64::from(SLOT));
        let fuel = self.fuel_val();
        let depth = self.b.ins().iadd_imm_s(self.depthv, -1);
        let zero = self.i64c(0);
        let mut cargs = vec![self.ctxv, cbase, fuel, depth, zero];
        if has_retp(callee) {
            let retp = self
                .b
                .ins()
                .iadd_imm_s(self.basev, i64::from(dst) * i64::from(SLOT));
            cargs.push(retp);
        }
        cargs.extend(argv);
        // The callee may change anything: no guard fact survives the call
        // (on any path below).
        let kill_at_call = |t: &mut Self| t.facts = Facts::default();
        // A callee that left machine code (or a nested run that faulted):
        // become an interpreter frame that resumes after the call. Built
        // from the state before the call (the paths below only change
        // registers from `args` on, which are dead after it).
        let unwind = self.b.create_block();
        self.b.set_cold_block(unwind);
        let after = self.b.create_block();
        let ret_k = Class::of(&callee.ret);
        let before = self.st.clone();
        // A callee that leaves no heap value behind (nor do its callees)
        // leaves the slots from `args` on as they were: those that held no
        // heap value still hold none, and their next definitions need no
        // drop check.
        let heap_free: Option<Vec<bool>> = self
            .module
            .jit
            .heap_free_call(self.module, usize::from(func))
            .then(|| {
                (usize::from(args)..self.an.nregs)
                    .map(|r| self.st[r].heap)
                    .collect()
            });
        // The fuel check point after the call, tested together with the
        // result: one compare on the hot path.
        let need = self.fuel_check_after(pc);
        // What the unwind path writes back, passed to it as block
        // arguments (see `Cold`).
        let ustore: Vec<(usize, Class)> = (0..self.an.nregs)
            .filter(|&r| r != usize::from(dst) && self.st[r].dirty && self.an.live(pc + 1, r))
            .filter_map(|r| self.st[r].k.map(|k| (r, k)))
            .collect();
        let uregs = self.anchor_regs(&ustore);
        let uargs = self.carry_params(unwind, &uregs);
        let res: Vec<ir::Value> = if usize::from(func) == self.fidx {
            kill_at_call(self);
            let inst = self.b.ins().call(self.self_ref, &cargs);
            self.b.inst_results(inst).to_vec()
        } else {
            let csig = internal_sig(callee);
            let sref = self.b.import_signature(csig);
            let table = self.b.ins().load(types::I64, flags(), self.ctxv, OFF_TABLE);
            let addr = self
                .b
                .ins()
                .load(types::I64, flags(), table, i32::from(func) * 8);
            // No machine code (yet): the nested path below. A cold callee
            // is compiled there once it is hot (the nested interpreter
            // polls the JIT at its first instruction, like any call).
            let interp = self.b.create_block();
            let docall = self.b.create_block();
            let ap = self.b.append_block_param(docall, types::I64);
            self.b
                .ins()
                .brif(addr, docall, &[BlockArg::from(addr)], interp, NOARGS);

            // A callee without machine code (cold, refused or abandoned):
            // the interpreter runs it nested, on the same register stack,
            // and machine code continues after the call.
            self.switch_to(interp);
            for (i, ty) in callee.params.iter().enumerate() {
                if Class::of(ty).is_some() {
                    self.flush(usize::from(args) + i);
                }
            }
            let fuel = self.fuel_val();
            let (ctxv, base) = (self.ctxv, self.basev);
            let fi = self.i64c(i64::from(func));
            let av = self.i64c(i64::from(args));
            let dv = self.i64c(i64::from(dst));
            let depthv = self.depthv;
            let sig = self.sig("call_interp", &[types::I64; 7], &[types::I64]);
            let r = self.call_helper(
                sig,
                self.h.call_interp,
                &[ctxv, base, fi, av, dv, fuel, depthv],
            )[0];
            // -2: not possible here, nothing happened: the interpreter
            // makes the call (a soft exit before it).
            let cannot = self.b.ins().icmp_imm_s(IntCC::Equal, r, -2);
            self.guard_soft(cannot, pc, ctx::SOFT_NO_CODE);
            let neg = self.b.ins().icmp_imm_s(IntCC::SignedLessThan, r, 0);
            let ok = self.b.create_block();
            self.b.ins().brif(neg, unwind, &uargs, ok, NOARGS);
            self.b.seal_block(ok);
            self.switch_to(ok);
            self.set_fuel(r);
            self.after_call(args, dst, None, None, heap_free.as_deref());
            // The result and the fuel check point after the call leave
            // after it (its segment not charged).
            self.raw_fuel = Some(r);
            self.pc = pc + 1;
            if let Some(k) = ret_k {
                // The result is in the register file: load it (a tag
                // mismatch leaves after the call).
                let got = self.get(usize::from(dst), k);
                got.ok_or("call result class")?;
            }
            if need > 0 {
                let short = self.b.ins().icmp_imm_s(IntCC::SignedLessThan, r, need);
                self.guard_soft(short, pc + 1, ctx::SOFT_LIMIT);
            }
            self.pc = pc;
            self.raw_fuel = None;
            self.b.ins().jump(after, NOARGS);
            let interp_st = self.st.clone();
            self.st = before.clone();

            self.switch_to(docall);
            kill_at_call(self);
            let inst = self.b.ins().call_indirect(sref, ap, &cargs);
            let res = self.b.inst_results(inst).to_vec();
            // Checked below: both paths end in the same register states.
            self.after_interp = Some(interp_st);
            res
        };
        // `r0 < 0`: the callee left machine code; `0 <= r0 < need`: it
        // returned, but the fuel does not cover the check point after the
        // call. Both are rare: one compare decides, a cold block tells
        // them apart.
        let r0 = res[0];
        let cont = self.b.create_block();
        if need > 0 {
            let low = self.b.ins().icmp_imm_s(IntCC::SignedLessThan, r0, need);
            let x = self.b.create_block();
            self.b.set_cold_block(x);
            self.b.ins().brif(low, x, NOARGS, cont, NOARGS);
            self.b.seal_block(x);
            self.switch_to(x);
            let neg = self.b.ins().icmp_imm_s(IntCC::SignedLessThan, r0, 0);
            let y = self.b.create_block();
            self.b.set_cold_block(y);
            self.b.ins().brif(neg, unwind, &uargs, y, NOARGS);
            self.b.seal_block(y);
            self.switch_to(y);
            // Returned, short of fuel: leave before `pc + 1` with the
            // call's effects done, as the check point would.
            self.set_fuel(r0);
            self.after_call(args, dst, ret_k, Some(&res[1..]), heap_free.as_deref());
            self.limit_dirty(pc + 1);
            let w = self.b.ins().iconst(types::I8, i64::from(ctx::SOFT_LIMIT));
            let ctxv = self.ctxv;
            self.b.ins().store(flags(), w, ctxv, OFF_EXIT_SOFT);
            self.raw_fuel = Some(r0);
            self.jump_exit(pc + 1);
            self.raw_fuel = None;
            self.st = before.clone();
        } else {
            let neg = self.b.ins().icmp_imm_s(IntCC::SignedLessThan, r0, 0);
            self.b.ins().brif(neg, unwind, &uargs, cont, NOARGS);
        }
        self.b.seal_block(cont);
        self.switch_to(cont);
        self.set_fuel(r0);
        self.after_call(args, dst, ret_k, Some(&res[1..]), heap_free.as_deref());
        self.b.ins().jump(after, NOARGS);
        if let Some(other) = self.after_interp.take() {
            // The nested path's result is clean in memory where the native
            // path's is dirty: dirty covers both.
            for r in 0..self.an.nregs {
                let (a, b) = (other[r], self.st[r]);
                if a.k != b.k || (a.heap && !b.heap) || (a.dirty && !b.dirty) {
                    return Err(format!("call paths disagree on register {r}"));
                }
            }
        }

        let after_st = self.st.clone();
        self.st = before;
        self.switch_to(unwind);
        self.enter_cold(unwind, 0, &uregs);
        // After a caught panic, leave at once: `jit::enter` resumes it,
        // and no frame needs building.
        let panicked = self
            .b
            .ins()
            .load(types::I8, flags(), self.ctxv, OFF_PANICKED);
        let go = self.b.create_block();
        self.b.set_cold_block(go);
        let fl = self.fail_blk;
        self.b.ins().brif(panicked, fl, NOARGS, go, NOARGS);
        self.switch_in_cold(go);
        for &(r, _) in &ustore {
            self.store_reg(r);
        }
        let (ctxv, base) = (self.ctxv, self.basev);
        let fi = self.i64c(self.fidx as i64);
        let rpc = self.i64c(pc as i64 + 1);
        let d = self.i64c(i64::from(dst));
        let sig = self.sig("push", &[types::I64; 5], &[]);
        self.call_helper(sig, self.h.push_frame, &[ctxv, fi, rpc, base, d]);
        let fl = self.fail_blk;
        self.b.ins().jump(fl, NOARGS);

        self.st = after_st;
        self.switch_to(after);
        if need > 0 {
            self.checked_at = Some(pc + 1);
        }
        Ok(())
    }

    /// The fuel a return reports: `fuel`, or the helper result `r` if it
    /// is negative (the helper caught a panic): a negative result makes
    /// the callers unwind at once, and `jit::enter` resumes the panic.
    fn unless_panicked(&mut self, r: ir::Value, fuel: ir::Value) -> ir::Value {
        let neg = self.b.ins().icmp_imm_s(IntCC::SignedLessThan, r, 0);
        self.b.ins().select(neg, r, fuel)
    }

    fn ret(&mut self, pc: usize, src: Option<Reg>) -> R<()> {
        let keep = i64::from(self.f.keep_receiver);
        let nregs = i64::from(self.f.num_regs);
        let clear = self.f.clear_on_return;
        let (ctxv, base) = (self.ctxv, self.basev);
        let i64t = types::I64;
        // A `mut fn` hands its receiver back to the caller in register 0
        // (the interpreter keeps it there): it must be in memory.
        if self.f.keep_receiver {
            self.flush(0);
        }
        match (self.ret, src) {
            (Some(k), Some(s)) => {
                let Some(v) = self.op(s, k) else {
                    return Ok(());
                };
                let mut f = self.fuel_val();
                if clear {
                    let sig = self.sig("release", &[i64t; 4], &[i64t]);
                    let (a, b) = (self.i64c(keep), self.i64c(nregs));
                    let r = self.call_helper(sig, self.h.release, &[ctxv, base, a, b])[0];
                    f = self.unless_panicked(r, f);
                }
                let mut out = vec![f];
                out.extend(v);
                self.b.ins().return_(&out);
            }
            (Some(_), None) => {
                // `return` without a value from a function with a plain
                // result: the interpreter decides what happens.
                self.force_deopt(pc);
            }
            (None, Some(s)) => {
                self.flush(usize::from(s));
                let sig = self.sig("retmem", &[i64t; 6], &[i64t]);
                let sv = self.i64c(i64::from(s));
                let (a, b) = if clear {
                    (self.i64c(keep), self.i64c(nregs))
                } else {
                    (self.i64c(0), self.i64c(0))
                };
                let retp = self.retpv.ok_or("no result slot")?;
                let r = self.call_helper(sig, self.h.ret_mem, &[ctxv, base, sv, retp, a, b])[0];
                let f = self.fuel_val();
                let f = self.unless_panicked(r, f);
                self.b.ins().return_(&[f]);
            }
            (None, None) => {
                if clear {
                    let sig = self.sig("release", &[i64t; 4], &[i64t]);
                    let (a, b) = (self.i64c(keep), self.i64c(nregs));
                    let r = self.call_helper(sig, self.h.release, &[ctxv, base, a, b])[0];
                    let neg = self.b.ins().icmp_imm_s(IntCC::SignedLessThan, r, 0);
                    let c = self.b.create_block();
                    let fl = self.fail_blk;
                    self.b.ins().brif(neg, fl, NOARGS, c, NOARGS);
                    self.b.seal_block(c);
                    self.switch_to(c);
                }
                let retp = self.retpv.ok_or("no result slot")?;
                self.drop_check_at(retp, 0, false);
                let t = self.b.ins().iconst(types::I8, i64::from(TAG_UNIT));
                self.b.ins().store(flags(), t, retp, 0);
                let f = self.fuel_val();
                self.b.ins().return_(&[f]);
            }
        }
        self.dead = true;
        Ok(())
    }
}
