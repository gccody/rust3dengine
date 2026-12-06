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
    OFF_EXIT_SOFT, OFF_GLOBALS, OFF_REGS_LIMIT, OFF_RET, OFF_SCRATCH, OFF_SELF, OFF_STACK_FLOOR,
    OFF_TABLE, PAYLOAD, PAYLOAD_BOOL, PAYLOAD_F32, SLOT, TAG_ARRAY, TAG_BOOL, TAG_ENTITY, TAG_ENUM,
    TAG_FIRST_HEAP, TAG_FLOAT, TAG_INT, TAG_QUAT, TAG_STRUCT, TAG_UNIT, TAG_VEC2, TAG_VEC3,
};
use super::helpers::Helpers;
use super::layout::{self, Layout};
use crate::builtins::Builtin;
use crate::bytecode::{Function, Instr, Module, Reg};
use crate::value::Value;
use cranelift_codegen::ir::condcodes::{FloatCC, IntCC};
use cranelift_codegen::ir::{
    self, AbiParam, BlockArg, InstBuilder, JumpTableData, MemFlagsData, Signature, UserFuncName,
    types,
};
use cranelift_codegen::isa::CallConv;
use cranelift_codegen::settings::{self, Configurable};
use cranelift_frontend::{FunctionBuilder, FunctionBuilderContext, Variable};
use cranelift_jit::{JITBuilder, JITModule};
use cranelift_module::{FuncId, Linkage, Module as _};
use std::collections::HashMap;

const NOARGS: &[BlockArg] = &[];

/// Most machine values a function may take as plain parameters.
const MAX_PARAM_VALUES: usize = 48;

/// Most dirty registers a side exit writes back. Every exit stores the
/// live dirty registers, so without a bound code size would grow with
/// (guards × live registers); past it, the translator writes registers
/// back in the hot path instead (each definition at most once), keeping
/// code size linear in the function's length.
const MAX_DIRTY: usize = 16;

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
    cx: cranelift_codegen::Context,
    fcx: FunctionBuilderContext,
    host_cc: CallConv,
    next: u64,
    /// Bytes of machine code generated so far.
    pub code_bytes: usize,
    /// IR instructions compiled so far (see [`MODULE_IR`]).
    pub ir_total: usize,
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
        let isa = cranelift_native::builder()
            .map_err(|e| e.to_string())?
            .finish(settings::Flags::new(fb))
            .map_err(|e| e.to_string())?;
        let host_cc = isa.default_call_conv();
        let jit = JITModule::new(JITBuilder::with_isa(
            isa,
            cranelift_module::default_libcall_names(),
        ));
        let cx = jit.make_context();
        Ok(Self {
            jit,
            cx,
            fcx: FunctionBuilderContext::new(),
            host_cc,
            next: 0,
            code_bytes: 0,
            ir_total: 0,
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
        // SAFETY: forwarded to the caller.
        unsafe { self.jit.free_memory() };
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
}

/// Offset of machine value `i` of a class in a slot.
fn comp_offset(k: Class, i: usize) -> i32 {
    match k {
        Class::Vec2 | Class::Vec3 | Class::Quat => PAYLOAD_F32 + 4 * i as i32,
        Class::Bool => PAYLOAD_BOOL,
        _ => PAYLOAD,
    }
}

/// Signature of the internal function of `f`.
fn internal_sig(f: &Function) -> Signature {
    let mut sig = Signature::new(CallConv::Tail);
    for _ in 0..6 {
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
pub(super) fn compile<C>(
    be: &mut Backend,
    module: &Module<C>,
    fidx: usize,
    an: &Analysis,
    h: &Helpers,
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
    if be.ir_total >= MODULE_IR || be.functions >= MODULE_FUNCTIONS {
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
    let built = {
        let self_ref = be.jit.declare_func_in_func(id, &mut be.cx.func);
        let mut b = FunctionBuilder::new(&mut be.cx.func, &mut be.fcx);
        let (r, over) = {
            let mut t = Tr::new(&mut b, module, f, fidx, an, h, self_ref, host_cc, lay);
            let r = t.build();
            (r, t.over)
        };
        if r.is_ok() {
            b.seal_all_blocks();
            b.finalize(tcfg);
        }
        r.map_err(|e| {
            if over {
                Refusal::Limit(e)
            } else {
                Refusal::Function(e)
            }
        })
    };
    // Whatever was built counts against the module's budget, also when the
    // function is refused.
    let ir_insts = be.cx.func.dfg.num_insts();
    be.ir_total += ir_insts;
    if let Err(e) = built {
        be.jit.clear_context(&mut be.cx);
        // Drops the SSA builder's per-variable maps (the context is reused).
        be.fcx = FunctionBuilderContext::new();
        return Err(e);
    }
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
    let t0 = std::time::Instant::now();
    if let Err(e) = be.jit.define_function(id, &mut be.cx) {
        be.jit.clear_context(&mut be.cx);
        return Err(Refusal::Backend(format!("code generation failed: {e:?}")));
    }
    let size = be
        .cx
        .compiled_code()
        .map_or(0, |c| c.code_info().total_size as usize);
    // The native stack reserve (`stack::RESERVE`) must hold the frame
    // that crosses the floor: larger frames stay interpreted (the code
    // just generated is never called).
    let frame = be.cx.compiled_code().and_then(|c| {
        c.buffer
            .frame_layout()
            .map(|l| l.frame_to_fp_offset as usize)
    });
    if frame.is_none_or(|f| f > MAX_FRAME) {
        be.jit.clear_context(&mut be.cx);
        return Err(Refusal::Limit(format!("frame too large ({frame:?} bytes)")));
    }
    be.code_bytes += size;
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
        let retp = b.ins().iadd_imm_s(ctxv, i64::from(OFF_RET));
        let mut args = vec![p[0], p[1], p[2], p[3], p[4], retp];
        for ap in isig.params.iter().skip(6) {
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
    be.jit.clear_context(&mut be.cx);
    r.map_err(|e| format!("code generation failed: {e:?}"))?;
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
    retpv: ir::Value,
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
    /// The last side-exit stub: its reported fuel (if not the segment's)
    /// and the registers (with classes) it writes back. A guard with the
    /// same key branches to it instead of emitting another (the values
    /// come from SSA variables, so differing definitions become block
    /// parameters).
    exit_stub: Option<ExitStub>,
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
#[derive(Clone, Copy, Debug)]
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
#[derive(Clone, Copy, Debug)]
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
#[derive(Clone, Copy, Debug)]
struct FieldFact {
    key: ElemKey,
    field: usize,
    k: Class,
}

/// What the guards already passed on every path to the current point
/// prove (see "Guard facts" in `docs/spark/jit.md`). Facts only live
/// along a straight line of guard continuations: every other block
/// switch, every helper or call, and every definition of a register they
/// are keyed on ends them.
#[derive(Clone, Debug, Default)]
struct Facts {
    arrs: Vec<ArrFact>,
    elems: Vec<ElemFact>,
    fields: Vec<FieldFact>,
}

/// Key and block of a shared side-exit stub (see `Tr::exit_stub`).
struct ExitStub {
    raw_fuel: Option<ir::Value>,
    regs: Vec<(usize, Class)>,
    blk: ir::Block,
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
    ) -> Self {
        let fuel = b.declare_var(types::I64);
        let blocks = an.blocks.iter().map(|_| b.create_block()).collect();
        let exit_blk = b.create_block();
        let fail_blk = b.create_block();
        b.set_cold_block(exit_blk);
        b.set_cold_block(fail_blk);
        // Placeholders until the entry block defines them.
        let entry = b.create_block();
        b.append_block_params_for_function_params(entry);
        b.switch_to_block(entry);
        let p = b.block_params(entry).to_vec();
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
            retpv: p[5],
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
            facts: Facts::default(),
            gens: vec![0; an.nregs],
            nvars: 1,
            after_interp: None,
            over: false,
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
        self.b.switch_to_block(blk);
    }

    /// Switches to `blk`, a block dominated by the current one whose only
    /// other predecessors (if any) are cold blocks that end in a side
    /// exit, keeping the guard facts `keep`.
    fn continue_in(&mut self, blk: ir::Block, keep: Facts) {
        self.b.switch_to_block(blk);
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

    /// The block a side exit before `pc` branches to, with its arguments:
    /// a stub that writes back the live dirty registers and leaves, shared
    /// by every exit with the same registers to write back (the pc and the
    /// fuel adjustment are block arguments, materialized only on the
    /// taken edge). Call [`Self::limit_dirty`] first, in the hot block,
    /// and [`Self::fill_exit`] once the branch to the stub ends the
    /// current block.
    fn exit_block(&mut self, pc: usize) -> (ir::Block, [BlockArg; 2], Option<Vec<(usize, Class)>>) {
        let regs = self.exit_regs(pc);
        debug_assert!(regs.len() <= MAX_DIRTY, "unbounded side exit");
        let pcv = self.i64c(pc as i64);
        let extra = i64::from(self.an.charged_after.get(pc).copied().unwrap_or(0));
        let extrav = self.i64c(extra);
        let args = [BlockArg::from(pcv), BlockArg::from(extrav)];
        if let Some(x) = &self.exit_stub
            && x.raw_fuel == self.raw_fuel
            && x.regs == regs
        {
            return (x.blk, args, None);
        }
        let d = self.b.create_block();
        self.b.set_cold_block(d);
        self.b.append_block_param(d, types::I64);
        self.b.append_block_param(d, types::I64);
        self.exit_stub = Some(ExitStub {
            raw_fuel: self.raw_fuel,
            regs: regs.clone(),
            blk: d,
        });
        (d, args, Some(regs))
    }

    /// Emits a new stub from [`Self::exit_block`] (the current block must
    /// be filled); the builder stays in the stub.
    fn fill_exit(&mut self, d: ir::Block, regs: Option<Vec<(usize, Class)>>) {
        let Some(regs) = regs else {
            return;
        };
        self.switch_to(d);
        let p = self.b.block_params(d).to_vec();
        for &(r, k) in &regs {
            let vals = self.read_var(r, k);
            let base = self.basev;
            store_value(self.b, k, &vals, base, Self::slot_off(r));
        }
        let fuel = match self.raw_fuel {
            Some(v) => v,
            None => {
                let f = self.b.use_var(self.fuel);
                self.b.ins().iadd(f, p[1])
            }
        };
        let ex = self.exit_blk;
        self.b
            .ins()
            .jump(ex, &[BlockArg::from(p[0]), BlockArg::from(fuel)]);
    }

    /// Emits the side exit before instruction `pc` in the current
    /// (fresh) block: live dirty registers are written back.
    fn emit_deopt(&mut self, pc: usize) {
        let regs = self.exit_regs(pc);
        debug_assert!(regs.len() <= MAX_DIRTY, "unbounded side exit");
        self.emit_deopt_stores(pc, &regs);
    }

    /// The body of a side exit before `pc` writing back `regs`.
    fn emit_deopt_stores(&mut self, pc: usize, regs: &[(usize, Class)]) {
        for &(r, k) in regs {
            let vals = self.read_var(r, k);
            let base = self.basev;
            store_value(self.b, k, &vals, base, Self::slot_off(r));
        }
        let fuel = match self.raw_fuel {
            Some(v) => v,
            None => {
                let f = self.b.use_var(self.fuel);
                let extra = i64::from(self.an.charged_after.get(pc).copied().unwrap_or(0));
                self.b.ins().iadd_imm_s(f, extra)
            }
        };
        let pcv = self.i64c(pc as i64);
        let ex = self.exit_blk;
        self.b
            .ins()
            .jump(ex, &[BlockArg::from(pcv), BlockArg::from(fuel)]);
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
            Fail::Exit(pc) => {
                let keep = self.facts.clone();
                self.limit_dirty(pc);
                // The stub's arguments (pc, fuel adjustment) are made and
                // passed in a cold block of their own: made in the hot
                // block, or passed on the conditional branch itself, they
                // would be materialized in the hot path.
                let e = self.b.create_block();
                self.b.set_cold_block(e);
                let c = self.b.create_block();
                self.b.ins().brif(fail, e, NOARGS, c, NOARGS);
                self.b.switch_to_block(e);
                let (d, args, fill) = self.exit_block(pc);
                self.b.ins().jump(d, &args);
                self.fill_exit(d, fill);
                self.continue_in(c, keep);
            }
            Fail::Slow(slow) => {
                let keep = self.facts.clone();
                let c = self.b.create_block();
                self.b.ins().brif(fail, slow, NOARGS, c, NOARGS);
                self.continue_in(c, keep);
            }
        }
    }

    /// [`Self::guard`] for a soft exit (`why`: a `ctx::SOFT_*` reason):
    /// a cold block records the reason and branches to the shared stub.
    fn guard_soft_shared(&mut self, fail: ir::Value, pc: usize, why: u8) {
        let keep = self.facts.clone();
        self.limit_dirty(pc);
        let mark = self.b.create_block();
        self.b.set_cold_block(mark);
        let c = self.b.create_block();
        self.b.ins().brif(fail, mark, NOARGS, c, NOARGS);
        self.switch_to(mark);
        let (d, args, fill) = self.exit_block(pc);
        let w = self.b.ins().iconst(types::I8, i64::from(why));
        let ctxv = self.ctxv;
        self.b.ins().store(flags(), w, ctxv, OFF_EXIT_SOFT);
        self.b.ins().jump(d, &args);
        self.fill_exit(d, fill);
        self.continue_in(c, keep);
    }

    /// Leaves machine code before `pc` if `fail` is true, flagging the
    /// exit as soft (`why`: a `ctx::SOFT_*` reason) so that it does not
    /// count towards abandoning the function. Not shared: rare.
    fn guard_soft(&mut self, fail: ir::Value, pc: usize, why: u8) {
        let keep = self.facts.clone();
        self.limit_dirty(pc);
        let d = self.b.create_block();
        self.b.set_cold_block(d);
        let c = self.b.create_block();
        self.b.ins().brif(fail, d, NOARGS, c, NOARGS);
        self.switch_to(d);
        let w = self.b.ins().iconst(types::I8, i64::from(why));
        let ctxv = self.ctxv;
        self.b.ins().store(flags(), w, ctxv, OFF_EXIT_SOFT);
        self.emit_deopt(pc);
        self.continue_in(c, keep);
    }

    /// Always leaves machine code before `pc` (an instruction that would
    /// fault, or whose operands are of a class it cannot be compiled
    /// for); the rest of the block is unreachable.
    fn force_deopt(&mut self, pc: usize) {
        self.limit_dirty(pc);
        let (d, args, fill) = self.exit_block(pc);
        self.b.ins().jump(d, &args);
        self.fill_exit(d, fill);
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

    /// Drops a heap value in the slot at `p + off`, if there is one.
    fn drop_check_at(&mut self, p: ir::Value, off: i32) {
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
        self.switch_to(c);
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
        let Some(acc) = acc else { return };
        let heap = self.b.ins().band_imm_s(acc, i64::from(TAG_FIRST_HEAP));
        self.guard_soft_shared(heap, pc, ctx::SOFT_LIMIT);
    }

    /// Defines register `r` as a plain value computed by machine code.
    fn def(&mut self, r: usize, k: Class, vals: &[ir::Value]) {
        self.bump(r);
        if self.st[r].heap {
            let base = self.basev;
            self.drop_check_at(base, Self::slot_off(r));
        }
        let vars = self.var(r, k);
        for (v, x) in vars.iter().zip(vals) {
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

    /// Register `r` was written in memory by a helper or callee.
    fn def_mem(&mut self, r: usize) {
        self.bump(r);
        self.st.set(r, MEM);
    }

    /// Register `r` gets a new value: facts keyed on its old one end.
    fn bump(&mut self, r: usize) {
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
        }
    }

    // ---- control flow ----

    /// The block to branch to for the edge to `target_pc`: the target
    /// itself if no reconciliation is needed, else a fresh block queued in
    /// `pending`.
    fn edge(&mut self, target_pc: usize, pending: &mut Vec<Pending>) -> R<ir::Block> {
        let bi = self.an.block_of[target_pc];
        if self.needs_reconcile(bi)? {
            let blk = self.b.create_block();
            pending.push(Pending { blk, target_pc });
            Ok(blk)
        } else {
            Ok(self.blocks[bi])
        }
    }

    fn needs_reconcile(&self, bi: usize) -> R<bool> {
        let start = self.an.blocks[bi].start;
        for r in 0..self.an.nregs {
            let s = self.st[r];
            let live = self.an.live(start, r);
            match self.an.entry[bi][r] {
                Ab::Reg(k) => match s.k {
                    Some(c) if c == k => {
                        if s.dirty && r >= self.dirty_cut[bi] {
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
        let saved = self.st.clone();
        let saved_raw = self.raw_fuel;
        let mut clean = Vec::new();
        for r in 0..self.an.nregs {
            let live = self.an.live(start, r);
            match self.an.entry[bi][r] {
                Ab::Reg(k) => {
                    if r >= self.dirty_cut[bi] {
                        // Clean on entry (see `dirty_cut`).
                        self.flush(r);
                    }
                    if self.st[r].k.is_none() {
                        // Live in memory here, cached at the target: load
                        // it; a mismatch leaves before the target (its
                        // segment is not charged yet).
                        let f = self.b.use_var(self.fuel);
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
        if !clean.is_empty() {
            // Not charged yet: leaves with the fuel as it is.
            let f = self.b.use_var(self.fuel);
            self.raw_fuel = Some(f);
            self.require_clean(&clean, target_pc);
            self.raw_fuel = saved_raw;
        }
        let blk = self.blocks[bi];
        self.b.ins().jump(blk, NOARGS);
        self.st = saved;
        Ok(())
    }

    fn fill_pending(&mut self, pending: Vec<Pending>) -> R<()> {
        for p in pending {
            self.switch_to(p.blk);
            self.reconcile_and_jump(p.target_pc)?;
        }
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
        self.b.def_var(self.fuel, fuelp);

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

            // Native call entry: check the native stack, then start with
            // the plain parameters in variables.
            self.switch_to(normal);
            let sp = self.b.ins().get_stack_pointer(types::I64);
            let floor = self
                .b
                .ins()
                .load(types::I64, flags(), ctxv, OFF_STACK_FLOOR);
            let low = self.b.ins().icmp(IntCC::UnsignedLessThan, sp, floor);
            self.st = RegStates::new(vec![MEM; self.an.nregs]);
            let mut i = 6;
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
            self.raw_fuel = Some(fuelp);
            self.pc = 0;
            self.guard_soft(low, 0, ctx::SOFT_LIMIT);
            self.raw_fuel = None;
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

        // The body.
        for bi in 0..self.an.blocks.len() {
            let entry_state = &self.an.entry[bi];
            if entry_state.iter().all(|a| *a == Ab::Unset) && self.an.nregs > 0 {
                continue;
            }
            let blk = self.blocks[bi];
            self.switch_to(blk);
            let cut = self.dirty_cut[bi];
            self.st = RegStates::new(
                entry_state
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
        }
        Ok(())
    }

    /// Charges the fuel segment starting at `pc`. At a check point
    /// (`analysis::fuel_checks`) it first leaves before `pc`, with the
    /// fuel unchanged, unless the budget covers every charge up to the
    /// next check point; elsewhere a dominating check has covered it.
    /// Such an exit is soft: running out of budget says nothing about the
    /// code.
    fn charge(&mut self, pc: usize) {
        let n = i64::from(self.an.charged_after[pc]);
        let f = self.b.use_var(self.fuel);
        let need = i64::from(self.an.fuel_check[pc]);
        if need > 0 {
            let short = self.b.ins().icmp_imm_s(IntCC::SignedLessThan, f, need);
            self.raw_fuel = Some(f);
            self.guard_soft_shared(short, pc, ctx::SOFT_LIMIT);
            self.raw_fuel = None;
        }
        let nf = self.b.ins().iadd_imm_s(f, -n);
        self.b.def_var(self.fuel, nf);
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
        let f = self.b.use_var(self.fuel);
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
        let negb = self.b.create_block();
        self.b.set_cold_block(negb);
        let ok = self.b.create_block();
        self.b.ins().brif(neg, negb, NOARGS, ok, NOARGS);
        self.switch_to(negb);
        let is_deopt = self.b.ins().icmp_imm_s(IntCC::Equal, r, -2);
        let d = self.b.create_block();
        self.b.set_cold_block(d);
        let fl = self.fail_blk;
        self.b.ins().brif(is_deopt, d, NOARGS, fl, NOARGS);
        self.switch_to(d);
        self.emit_deopt(pc);
        self.switch_to(ok);
        let nf = self.b.ins().iadd_imm_s(r, -rest);
        self.b.def_var(self.fuel, nf);
        if let Some(from) = e.clobber_from {
            for r in usize::from(from)..self.an.nregs {
                self.def_mem(r);
            }
        }
        for &(r, _) in &e.defs {
            self.def_mem(usize::from(r));
        }
        // Conditional iteration instructions: the helper left the decision.
        if let Instr::ForEach { target, .. } | Instr::ForMap { target, .. } = self.f.code[pc] {
            let s = self.b.ins().load(types::I64, flags(), ctxv, OFF_SCRATCH);
            self.branch(s, target as usize, pc + 1)?;
        }
        Ok(())
    }

    #[allow(clippy::too_many_lines)]
    fn instr(&mut self, pc: usize) -> R<()> {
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
                self.drop_check_at(g, off);
                store_value(self.b, k, &v, g, off);
                // End of a write-back sequence: raise a deferred fault.
                let crit = self
                    .b
                    .ins()
                    .load(types::I8, flags(), self.ctxv, OFF_CRITICAL);
                let cb = self.b.create_block();
                self.b.set_cold_block(cb);
                let cont = self.b.create_block();
                self.b.ins().brif(crit, cb, NOARGS, cont, NOARGS);
                self.switch_to(cb);
                let f = self.b.use_var(self.fuel);
                let fi = self.i64c(self.fidx as i64);
                let pcv = self.i64c(pc as i64);
                let (ctxv, base) = (self.ctxv, self.basev);
                let sig = self.sig("step", &[types::I64; 5], &[types::I64]);
                let r = self.call_helper(sig, self.h.end_critical, &[ctxv, base, fi, pcv, f])[0];
                let neg = self.b.ins().icmp_imm_s(IntCC::SignedLessThan, r, 0);
                let fl = self.fail_blk;
                self.b.ins().brif(neg, fl, NOARGS, cont, NOARGS);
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
                t.call_helper(sig, t.h.fmod, &[x, y])[0]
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
    // Every pointer below is derived, inside the emission of one
    // instruction, from a `Value` slot of the frame or of the globals that
    // holds a strong reference for the whole instruction, and is checked
    // before it is followed: the slot's tag before its payload is used as
    // an address, the array's borrow flag and storage kind before its
    // buffer, the index against the length read in the same straight line,
    // the element's (or field's) tag before its payload. No helper or call
    // runs between those checks and the access (slow paths branch away
    // and never come back to use them), so nothing can reallocate, free or
    // retype the container in between: no pointer outlives the
    // instruction that loaded it. See `docs/spark/jit.md`, invariants 9-12.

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
        if need_len || need_unique {
            let mut bad = None;
            if need_len {
                bad = Some(self.b.ins().icmp_imm_s(
                    IntCC::UnsignedLessThanOrEqual,
                    f.nfields,
                    i64::try_from(field).unwrap_or(i64::MAX),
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
                    e.proven = e.proven.max(field + 1);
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
        let plain = self
            .facts
            .fields
            .iter()
            .any(|f| f.key == key && f.field == field);
        if plain {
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
        if !field_store {
            return Facts::default();
        }
        let keep = |k: &ElemKey| match *k {
            ElemKey::Index(..) => false,
            ElemKey::Reg(r, _) => Some(r) != reg,
        };
        Facts {
            arrs: before.arrs,
            elems: before.elems.into_iter().filter(|f| keep(&f.key)).collect(),
            fields: before.fields.into_iter().filter(|f| keep(&f.key)).collect(),
        }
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
    fn end_critical_check(&mut self, pc: usize) {
        let crit = self
            .b
            .ins()
            .load(types::I8, flags(), self.ctxv, OFF_CRITICAL);
        let cb = self.b.create_block();
        self.b.set_cold_block(cb);
        let cont = self.b.create_block();
        self.b.ins().brif(crit, cb, NOARGS, cont, NOARGS);
        self.switch_to(cb);
        let rest = i64::from(self.an.charged_after[pc]) - 1;
        let f = self.b.use_var(self.fuel);
        let f = self.b.ins().iadd_imm_s(f, rest);
        let fi = self.i64c(self.fidx as i64);
        let pcv = self.i64c(pc as i64);
        let (ctxv, base) = (self.ctxv, self.basev);
        let sig = self.sig("step", &[types::I64; 5], &[types::I64]);
        let r = self.call_helper(sig, self.h.end_critical, &[ctxv, base, fi, pcv, f])[0];
        let neg = self.b.ins().icmp_imm_s(IntCC::SignedLessThan, r, 0);
        let fl = self.fail_blk;
        self.b.ins().brif(neg, fl, NOARGS, cont, NOARGS);
        self.switch_to(cont);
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
                if self.elem_fact(key).is_none() {
                    let base = self.basev;
                    self.struct_fact(&l, key, base, Self::slot_off(r), true, exit);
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
                let slow = self.b.create_block();
                self.b.set_cold_block(slow);
                let join = self.b.create_block();
                let on = Fail::Slow(slow);
                let r = usize::from(dst);
                let key = ElemKey::Reg(r, self.gen_of(r));
                if self.elem_fact(key).is_none() {
                    let base = self.basev;
                    self.struct_fact(&l, key, base, Self::slot_off(r), false, on);
                }
                let fi = usize::from(field);
                let a = self
                    .fact_field_addr(key, fi, true, on)
                    .ok_or("struct fact")?;
                self.fact_store_field(key, a, fi, k, &vals, on);
                self.b.ins().jump(join, NOARGS);
                // Slow path: the interpreter's handler (copy on write,
                // dropping the old field value, faults).
                self.switch_to(slow);
                let saved = self.st.clone();
                self.flush(usize::from(src));
                self.step(pc, e)?;
                self.b.ins().jump(join, NOARGS);
                self.st = saved;
                self.switch_to(join);
                self.facts = Self::facts_after_store_helper(before, true, Some(r));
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
                let a = self.elem_addr(data, len, iv, raw_size(k), exit);
                self.load_raw(a, k)
            }
            Some(fi) => {
                let key = self.elem_key(src, idx);
                if self.elem_fact(key).is_none() {
                    let Some((data, len)) = self.fact_array(l, src, KIND_VALUES, false, exit)
                    else {
                        self.force_deopt(pc);
                        return;
                    };
                    let slot = self.elem_addr(data, len, iv, i64::from(SLOT), exit);
                    self.struct_fact(l, key, slot, 0, true, exit);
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
        let before = self.facts.clone();
        let slow = self.b.create_block();
        self.b.set_cold_block(slow);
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
                if self.elem_fact(key).is_none() {
                    let slot = self.elem_addr(data, len, iv, i64::from(SLOT), on);
                    self.struct_fact(l, key, slot, 0, false, on);
                }
                let a = self
                    .fact_field_addr(key, fi, true, on)
                    .ok_or("struct fact")?;
                self.fact_store_field(key, a, fi, k, &vals, on);
            }
        }
        self.b.ins().jump(join, NOARGS);
        // Slow path: the instruction's helper, with the source in memory.
        self.switch_to(slow);
        let saved = self.st.clone();
        self.flush(usize::from(src));
        if !self.lean(pc, e)? {
            return Err("no helper for an inline store".to_string());
        }
        self.b.ins().jump(join, NOARGS);
        self.st = saved;
        self.switch_to(join);
        self.facts = Self::facts_after_store_helper(before, field.is_some(), None);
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
            self.drop_check_at(b0, vo);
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
    fn check_fault(&mut self, r: ir::Value, pc: usize, fuel: Option<ir::Value>) {
        let neg = self.b.ins().icmp_imm_s(IntCC::SignedLessThan, r, 0);
        let fb = self.b.create_block();
        self.b.set_cold_block(fb);
        let ok = self.b.create_block();
        self.b.ins().brif(neg, fb, NOARGS, ok, NOARGS);
        self.switch_to(fb);
        let ctxv = self.ctxv;
        if let Some(f) = fuel {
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
        self.switch_to(ok);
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
        let r = match instr {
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
                let f = self.b.use_var(self.fuel);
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
            self.b.def_var(self.fuel, nf);
        } else {
            let f = self.b.use_var(self.fuel);
            let fx = self.b.ins().iadd_imm_s(f, rest);
            self.check_fault(r, pc, Some(fx));
        }
        for &(r, _) in &e.defs {
            self.def_mem(usize::from(r));
        }
        Ok(true)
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
            b => {
                let addr = super::helpers::math2(b).ok_or("builtin plan")?;
                let sig = self.sig("math2", &[types::F64, types::F64], &[types::F64]);
                vec![self.call_helper(sig, addr, &[x[0], y[0]])[0]]
            }
        };
        self.def(usize::from(dst), kr, &out);
        Ok(())
    }

    fn builtin_window(&mut self, bi: Builtin, args: Reg, dst: Reg) -> R<()> {
        use Builtin as B;
        let (ks, kr) = analysis::inline_window(bi).ok_or("builtin plan")?;
        let mut xs = Vec::new();
        for (i, k) in ks.iter().enumerate() {
            let Some(v) = self.op1(args + i as Reg, *k) else {
                return Ok(());
            };
            xs.push(v);
        }
        let out = match bi {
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
    fn call(&mut self, pc: usize, func: u16, args: Reg, dst: Reg) -> R<()> {
        let callee = self
            .module
            .functions
            .get(usize::from(func))
            .ok_or("invalid call")?;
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
        // Limits: anything the interpreter would refuse (or have to grow
        // the stacks for) is left to it.
        let no_depth = self
            .b
            .ins()
            .icmp_imm_s(IntCC::SignedLessThanOrEqual, self.depthv, 0);
        self.guard_soft(no_depth, pc, ctx::SOFT_LIMIT);
        let limit = self
            .b
            .ins()
            .load(types::I64, flags(), self.ctxv, OFF_REGS_LIMIT);
        let end_off = (i64::from(args) + i64::from(callee.num_regs)) * i64::from(SLOT);
        let end = self.b.ins().iadd_imm_s(self.basev, end_off);
        let over = self.b.ins().icmp(IntCC::UnsignedGreaterThan, end, limit);
        self.guard_soft(over, pc, ctx::SOFT_LIMIT);

        let cbase = self
            .b
            .ins()
            .iadd_imm_s(self.basev, i64::from(args) * i64::from(SLOT));
        let retp = self
            .b
            .ins()
            .iadd_imm_s(self.basev, i64::from(dst) * i64::from(SLOT));
        let fuel = self.b.use_var(self.fuel);
        let depth = self.b.ins().iadd_imm_s(self.depthv, -1);
        let zero = self.i64c(0);
        let mut cargs = vec![self.ctxv, cbase, fuel, depth, zero, retp];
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
            let fuel = self.b.use_var(self.fuel);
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
            self.b.ins().brif(neg, unwind, NOARGS, ok, NOARGS);
            self.switch_to(ok);
            self.b.def_var(self.fuel, r);
            for x in usize::from(args)..self.an.nregs {
                self.def_mem(x);
            }
            self.def_mem(usize::from(dst));
            if let Some(k) = ret_k {
                // The result is in the register file: load it (a tag
                // mismatch leaves after the call, its segment not charged).
                self.raw_fuel = Some(r);
                self.pc = pc + 1;
                let got = self.get(usize::from(dst), k);
                self.pc = pc;
                self.raw_fuel = None;
                got.ok_or("call result class")?;
            }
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
        let r0 = res[0];
        let neg = self.b.ins().icmp_imm_s(IntCC::SignedLessThan, r0, 0);
        let cont = self.b.create_block();
        self.b.ins().brif(neg, unwind, NOARGS, cont, NOARGS);

        self.switch_to(cont);
        self.b.def_var(self.fuel, r0);
        for r in usize::from(args)..self.an.nregs {
            self.def_mem(r);
        }
        match ret_k {
            Some(k) => self.def(usize::from(dst), k, &res[1..]),
            None => self.def_mem(usize::from(dst)),
        }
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
        for r in 0..self.an.nregs {
            if r != usize::from(dst)
                && self.st[r].k.is_some()
                && self.st[r].dirty
                && self.an.live(pc + 1, r)
            {
                self.store_reg(r);
            }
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
                let mut f = self.b.use_var(self.fuel);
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
                let retp = self.retpv;
                let r = self.call_helper(sig, self.h.ret_mem, &[ctxv, base, sv, retp, a, b])[0];
                let f = self.b.use_var(self.fuel);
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
                    self.switch_to(c);
                }
                let retp = self.retpv;
                self.drop_check_at(retp, 0);
                let t = self.b.ins().iconst(types::I8, i64::from(TAG_UNIT));
                self.b.ins().store(flags(), t, retp, 0);
                let f = self.b.use_var(self.fuel);
                self.b.ins().return_(&[f]);
            }
        }
        self.dead = true;
        Ok(())
    }
}
