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
    OFF_GLOBALS, OFF_REGS_LIMIT, OFF_RET, OFF_SCRATCH, OFF_SELF, OFF_STACK_FLOOR, OFF_TABLE,
    PAYLOAD, SLOT, TAG_BOOL, TAG_ENTITY, TAG_FIRST_HEAP, TAG_FLOAT, TAG_INT, TAG_QUAT, TAG_UNIT,
    TAG_VEC2, TAG_VEC3,
};
use super::helpers::Helpers;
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

fn flags() -> MemFlagsData {
    MemFlagsData::trusted()
}

/// `SPARK_JIT_DUMP=1`: print the IR and code size of every compiled
/// function to stderr.
pub(super) fn dump_enabled() -> bool {
    static DUMP: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *DUMP.get_or_init(|| std::env::var("SPARK_JIT_DUMP").is_ok_and(|v| !v.is_empty() && v != "0"))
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

/// Offset of machine value `i` of a class in a slot.
fn comp_offset(k: Class, i: usize) -> i32 {
    match k {
        Class::Vec2 | Class::Vec3 | Class::Quat => PAYLOAD + 4 * i as i32,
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

/// Compiles function `fidx` of `module`.
pub(super) fn compile<C>(
    be: &mut Backend,
    module: &Module<C>,
    fidx: usize,
    _table: *const usize,
    h: &Helpers,
) -> Result<Compiled, String> {
    let f = module
        .functions
        .get(fidx)
        .ok_or_else(|| "no such function".to_string())?;
    let an = analysis::analyze(module, fidx)?;
    if f.params.len() > an.nregs {
        return Err("more parameters than registers".to_string());
    }
    let plain_values: usize = f
        .params
        .iter()
        .filter_map(Class::of)
        .map(Class::width)
        .sum();
    if plain_values > MAX_PARAM_VALUES {
        return Err("too many parameters".to_string());
    }
    let sig = internal_sig(f);
    let name = be.fresh_name("fn");
    let id = be
        .jit
        .declare_function(&name, Linkage::Local, &sig)
        .map_err(|e| e.to_string())?;
    be.cx.func.signature = sig.clone();
    be.cx.func.name = UserFuncName::user(0, id.as_u32());
    let host_cc = be.host_cc;
    let tcfg = be.jit.target_config();
    let built = {
        let self_ref = be.jit.declare_func_in_func(id, &mut be.cx.func);
        let mut b = FunctionBuilder::new(&mut be.cx.func, &mut be.fcx);
        let r = {
            let mut t = Tr::new(&mut b, module, f, fidx, &an, h, self_ref, host_cc);
            t.build()
        };
        if r.is_ok() {
            b.seal_all_blocks();
            b.finalize(tcfg);
        }
        r
    };
    if let Err(e) = built {
        be.jit.clear_context(&mut be.cx);
        be.fcx = FunctionBuilderContext::new();
        return Err(e);
    }
    let dump = dump_enabled();
    if dump {
        eprintln!(
            "spark jit: `{}` (#{fidx})\n{}",
            f.name,
            be.cx.func.display()
        );
    }
    if let Err(e) = be.jit.define_function(id, &mut be.cx) {
        be.jit.clear_context(&mut be.cx);
        return Err(format!("code generation failed: {e:?}"));
    }
    let size = be
        .cx
        .compiled_code()
        .map_or(0, |c| c.code_info().total_size as usize);
    be.code_bytes += size;
    if dump {
        eprintln!("spark jit: `{}`: {size} bytes of machine code", f.name);
    }
    be.jit.clear_context(&mut be.cx);

    let host_id = host_wrapper(be, f, id, &sig)?;
    be.jit
        .finalize_definitions()
        .map_err(|e| format!("finalizing code failed: {e}"))?;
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
    st: Vec<Rs>,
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
            st: vec![MEM; an.nregs],
            blocks,
            exit_blk,
            fail_blk,
            sigs: HashMap::new(),
            raw_fuel: None,
            dead: false,
            pc: 0,
        }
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

    /// Calls helper at `addr` with signature `sig`.
    fn call_helper(&mut self, sig: ir::SigRef, addr: usize, args: &[ir::Value]) -> Vec<ir::Value> {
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
            self.st[r].dirty = false;
        }
    }

    /// Emits the side exit before instruction `pc` in the current
    /// (fresh) block: live dirty registers are written back.
    fn emit_deopt(&mut self, pc: usize) {
        for r in 0..self.an.nregs {
            if self.st[r].k.is_some() && self.st[r].dirty && self.an.live(pc, r) {
                self.store_reg(r);
            }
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
        let d = self.b.create_block();
        self.b.set_cold_block(d);
        let c = self.b.create_block();
        self.b.ins().brif(fail, d, NOARGS, c, NOARGS);
        self.b.switch_to_block(d);
        self.emit_deopt(pc);
        self.b.switch_to_block(c);
    }

    /// Always leaves machine code before `pc` (an instruction that would
    /// fault, or whose operands are of a class it cannot be compiled
    /// for); the rest of the block is unreachable.
    fn force_deopt(&mut self, pc: usize) {
        let d = self.b.create_block();
        self.b.set_cold_block(d);
        self.b.ins().jump(d, NOARGS);
        self.b.switch_to_block(d);
        self.emit_deopt(pc);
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
                self.st[r] = Rs {
                    k: Some(k),
                    dirty: false,
                    heap: false,
                };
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
        self.b.switch_to_block(d);
        let slot = self.b.ins().iadd_imm_s(p, i64::from(off));
        let sig = self.sig("drop", &[types::I64], &[]);
        self.call_helper(sig, self.h.drop_slot, &[slot]);
        self.b.ins().jump(c, NOARGS);
        self.b.switch_to_block(c);
    }

    /// Defines register `r` as a plain value computed by machine code.
    fn def(&mut self, r: usize, k: Class, vals: &[ir::Value]) {
        if self.st[r].heap {
            let base = self.basev;
            self.drop_check_at(base, Self::slot_off(r));
        }
        let vars = self.var(r, k);
        for (v, x) in vars.iter().zip(vals) {
            self.b.def_var(*v, *x);
        }
        self.st[r] = Rs {
            k: Some(k),
            dirty: true,
            heap: false,
        };
    }

    /// Register `r` was written in memory by a helper or callee.
    fn def_mem(&mut self, r: usize) {
        if let Some(s) = self.st.get_mut(r) {
            *s = MEM;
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
                    Some(c) if c == k => {}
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
        for r in 0..self.an.nregs {
            let live = self.an.live(start, r);
            match self.an.entry[bi][r] {
                Ab::Reg(k) => {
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
                        let base = self.basev;
                        self.drop_check_at(base, Self::slot_off(r));
                        self.st[r].heap = false;
                    }
                }
                Ab::Unset => return Err("edge into unanalyzed block".to_string()),
            }
        }
        let blk = self.blocks[bi];
        self.b.ins().jump(blk, NOARGS);
        self.st = saved;
        Ok(())
    }

    fn fill_pending(&mut self, pending: Vec<Pending>) -> R<()> {
        for p in pending {
            self.b.switch_to_block(p.blk);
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

            self.b.switch_to_block(ex);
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

            self.b.switch_to_block(fl);
            let z = self.ret_zeros();
            self.b.ins().return_(&z);

            // Native call entry: check the native stack, then start with
            // the plain parameters in variables.
            self.b.switch_to_block(normal);
            let sp = self.b.ins().get_stack_pointer(types::I64);
            let floor = self
                .b
                .ins()
                .load(types::I64, flags(), ctxv, OFF_STACK_FLOOR);
            let low = self.b.ins().icmp(IntCC::UnsignedLessThan, sp, floor);
            self.st = vec![MEM; self.an.nregs];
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
                    self.st[r] = Rs {
                        k: Some(k),
                        dirty: true,
                        heap: false,
                    };
                }
            }
            self.raw_fuel = Some(fuelp);
            self.pc = 0;
            self.guard(low, 0);
            self.raw_fuel = None;
            self.reconcile_and_jump(0)?;

            // Interpreter entries: load the cached registers of the entry
            // point's state from memory.
            self.b.switch_to_block(dispatch);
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
                self.b.switch_to_block(blk);
                self.st = vec![MEM; self.an.nregs];
                let bi = self.an.block_of[epc];
                self.raw_fuel = Some(fuelp);
                self.pc = epc;
                for r in 0..self.an.nregs {
                    if let Ab::Reg(k) = self.an.entry[bi][r] {
                        self.get(r, k).ok_or("entry class")?;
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
            self.b.switch_to_block(blk);
            self.st = entry_state
                .iter()
                .map(|a| match a {
                    Ab::Reg(k) => Rs {
                        k: Some(*k),
                        dirty: true,
                        heap: false,
                    },
                    Ab::Plain => Rs {
                        k: None,
                        dirty: false,
                        heap: false,
                    },
                    Ab::Mem | Ab::Unset => MEM,
                })
                .collect();
            self.dead = false;
            let (start, end) = (self.an.blocks[bi].start, self.an.blocks[bi].end);
            for pc in start..end {
                self.pc = pc;
                if self.an.seg_start[pc] {
                    self.charge(pc);
                }
                self.instr(pc)?;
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

    /// Charges the fuel segment starting at `pc`, leaving before it if the
    /// budget does not cover the whole segment.
    fn charge(&mut self, pc: usize) {
        let n = i64::from(self.an.charged_after[pc]);
        let f = self.b.use_var(self.fuel);
        let nf = self.b.ins().iadd_imm_s(f, -n);
        let neg = self.b.ins().icmp_imm_s(IntCC::SignedLessThan, nf, 0);
        self.raw_fuel = Some(f);
        self.guard(neg, pc);
        self.raw_fuel = None;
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
        self.b.switch_to_block(negb);
        let is_deopt = self.b.ins().icmp_imm_s(IntCC::Equal, r, -2);
        let d = self.b.create_block();
        self.b.set_cold_block(d);
        let fl = self.fail_blk;
        self.b.ins().brif(is_deopt, d, NOARGS, fl, NOARGS);
        self.b.switch_to_block(d);
        self.emit_deopt(pc);
        self.b.switch_to_block(ok);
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
            },
            &instr,
            &St(&self.st),
        );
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
                self.b.switch_to_block(cb);
                let f = self.b.use_var(self.fuel);
                let fi = self.i64c(self.fidx as i64);
                let pcv = self.i64c(pc as i64);
                let (ctxv, base) = (self.ctxv, self.basev);
                let sig = self.sig("step", &[types::I64; 5], &[types::I64]);
                let r = self.call_helper(sig, self.h.end_critical, &[ctxv, base, fi, pcv, f])[0];
                let neg = self.b.ins().icmp_imm_s(IntCC::SignedLessThan, r, 0);
                let fl = self.fail_blk;
                self.b.ins().brif(neg, fl, NOARGS, cont, NOARGS);
                self.b.switch_to_block(cont);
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
                            Self::slot_off(s) + PAYLOAD + 4 * i32::from(comp),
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
                        self.st[d].dirty = true;
                    }
                    Some(_) => self.force_deopt(pc),
                    None => {
                        self.guard_comp_tag(d, comp);
                        let base = self.basev;
                        self.b.ins().store(
                            flags(),
                            x,
                            base,
                            Self::slot_off(d) + PAYLOAD + 4 * i32::from(comp),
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
        self.b.switch_to_block(fb);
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
        self.b.switch_to_block(ok);
    }

    /// The hottest heap instructions, through their lean helpers; `false`
    /// if `instr` is not one of them.
    fn lean(&mut self, pc: usize, e: &analysis::Effect) -> R<bool> {
        use Instr as I;
        let instr = self.f.code[pc];
        if !matches!(
            instr,
            I::GetField { .. }
                | I::GetIndex { .. }
                | I::GetIndexField { .. }
                | I::GetGlobalIndex { .. }
                | I::GetGlobalIndexField { .. }
                | I::SetIndex { .. }
                | I::SetIndexField { .. }
                | I::SetGlobalIndexField { .. }
                | I::CallHost { .. }
        ) {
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
            _ => return Err("builtin plan".to_string()),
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
            _ => return Err("builtin plan".to_string()),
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
        // Limits: anything the interpreter would refuse (or have to grow
        // the stacks for) is left to it.
        let no_depth = self
            .b
            .ins()
            .icmp_imm_s(IntCC::SignedLessThanOrEqual, self.depthv, 0);
        self.guard(no_depth, pc);
        let limit = self
            .b
            .ins()
            .load(types::I64, flags(), self.ctxv, OFF_REGS_LIMIT);
        let end_off = (i64::from(args) + i64::from(callee.num_regs)) * i64::from(SLOT);
        let end = self.b.ins().iadd_imm_s(self.basev, end_off);
        let over = self.b.ins().icmp(IntCC::UnsignedGreaterThan, end, limit);
        self.guard(over, pc);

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
        let res: Vec<ir::Value> = if usize::from(func) == self.fidx {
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
            let missing = self.b.ins().icmp_imm_s(IntCC::Equal, addr, 0);
            let resolve = self.b.create_block();
            self.b.set_cold_block(resolve);
            let docall = self.b.create_block();
            let ap = self.b.append_block_param(docall, types::I64);
            self.b
                .ins()
                .brif(missing, resolve, NOARGS, docall, &[BlockArg::from(addr)]);
            self.b.switch_to_block(resolve);
            let fi = self.i64c(i64::from(func));
            let ctxv = self.ctxv;
            let sig = self.sig("resolve", &[types::I64, types::I64], &[types::I64]);
            let a2 = self.call_helper(sig, self.h.resolve, &[ctxv, fi])[0];
            let none = self.b.ins().icmp_imm_s(IntCC::Equal, a2, 0);
            let have = self.b.create_block();
            self.b
                .ins()
                .brif(none, docall, &[BlockArg::from(zero)], have, NOARGS);
            // (`docall` with address 0 is never taken: see below.)
            self.b.switch_to_block(have);
            self.b.ins().jump(docall, &[BlockArg::from(a2)]);
            self.b.switch_to_block(docall);
            // A callee without machine code: leave before the call.
            let nocode = self.b.ins().icmp_imm_s(IntCC::Equal, ap, 0);
            self.guard(nocode, pc);
            let inst = self.b.ins().call_indirect(sref, ap, &cargs);
            self.b.inst_results(inst).to_vec()
        };
        let r0 = res[0];
        let neg = self.b.ins().icmp_imm_s(IntCC::SignedLessThan, r0, 0);
        let unwind = self.b.create_block();
        self.b.set_cold_block(unwind);
        let cont = self.b.create_block();
        self.b.ins().brif(neg, unwind, NOARGS, cont, NOARGS);

        // The callee left machine code: become an interpreter frame that
        // resumes after the call.
        self.b.switch_to_block(unwind);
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

        self.b.switch_to_block(cont);
        self.b.def_var(self.fuel, r0);
        for r in usize::from(args)..self.an.nregs {
            self.def_mem(r);
        }
        match Class::of(&callee.ret) {
            Some(k) => self.def(usize::from(dst), k, &res[1..]),
            None => self.def_mem(usize::from(dst)),
        }
        Ok(())
    }

    fn ret(&mut self, pc: usize, src: Option<Reg>) -> R<()> {
        let keep = i64::from(self.f.keep_receiver);
        let nregs = i64::from(self.f.num_regs);
        let clear = self.f.clear_on_return;
        let (ctxv, base) = (self.ctxv, self.basev);
        let i64t = types::I64;
        match (self.ret, src) {
            (Some(k), Some(s)) => {
                let Some(v) = self.op(s, k) else {
                    return Ok(());
                };
                if clear {
                    let sig = self.sig("release", &[i64t; 4], &[]);
                    let (a, b) = (self.i64c(keep), self.i64c(nregs));
                    self.call_helper(sig, self.h.release, &[ctxv, base, a, b]);
                }
                let f = self.b.use_var(self.fuel);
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
                let sig = self.sig("retmem", &[i64t; 6], &[]);
                let sv = self.i64c(i64::from(s));
                let (a, b) = if clear {
                    (self.i64c(keep), self.i64c(nregs))
                } else {
                    (self.i64c(0), self.i64c(0))
                };
                let retp = self.retpv;
                self.call_helper(sig, self.h.ret_mem, &[ctxv, base, sv, retp, a, b]);
                let f = self.b.use_var(self.fuel);
                self.b.ins().return_(&[f]);
            }
            (None, None) => {
                if clear {
                    let sig = self.sig("release", &[i64t; 4], &[]);
                    let (a, b) = (self.i64c(keep), self.i64c(nregs));
                    self.call_helper(sig, self.h.release, &[ctxv, base, a, b]);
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
