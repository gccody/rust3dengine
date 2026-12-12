//! Code generation: typed IR → register bytecode.
//!
//! Registers are allocated with a simple stack discipline: parameters occupy
//! registers `0..n`, locals are allocated in scope order and temporaries are
//! allocated above them and released after each statement. Call arguments
//! are evaluated into a contiguous window at the top of the allocation so
//! the callee's frame can start directly at the first argument (no copying).
//!
//! Structs and enums are copy-on-write values: writing a field of a shared
//! value clones it first. To keep `a[i].hp -= 1` or `state.score += 1` from
//! copying the whole struct on every write, a field store first *detaches*
//! the container's reference (`ClearIndex`, `ClearGlobal`, `ClearField`), so
//! the loaded value is uniquely owned and updated in place, and then writes
//! it back. Detaching and writing back are emitted as one uninterrupted
//! instruction sequence, so no script code (and no fault) can observe the
//! container in between.

use crate::builtins::Builtin;
use crate::bytecode::{
    ExportInfo, ExportSlot, Function, GlobalInfo, GlobalInit, HostImport, ImportFn, Instr,
    LocalDebug, MessageHandler, Module, Reg, WaitKind,
};
use crate::check::{ImportKey, ScriptImportKey};
use crate::diagnostic::Diagnostic;
use crate::host::{HostRegistry, ScriptOp};
use crate::modules::Dependency;
use crate::span::Span;
use crate::tir::{
    BinOp, LocalId, TEnumArm, TExpr, TExprKind, TFunction, TGlobalInit, TPlace, TProgram, TStmt,
    UnOp,
};
use crate::types::Type;
use crate::value::Value;
use std::collections::HashMap;
use std::rc::Rc;

/// Generates a module from a checked program.
#[allow(clippy::too_many_lines)]
pub(crate) fn generate<C>(
    program: TProgram,
    registry: &HostRegistry<C>,
    path: &str,
    warnings: Vec<Diagnostic>,
    dependencies: Vec<Dependency>,
) -> Result<Module<C>, Vec<Diagnostic>> {
    let mut errors = Vec::new();
    let limit = usize::from(u16::MAX);
    let whole_file = Span::new(0, 0, 1, 1);
    if program.globals.len() > limit {
        errors.push(Diagnostic::error(
            format!("too many global variables (the limit is {limit})"),
            whole_file,
        ));
    }
    if program.imports.len() > limit {
        errors.push(Diagnostic::error(
            format!("too many distinct host functions used (the limit is {limit})"),
            whole_file,
        ));
    }
    if program.struct_types.len() > limit || program.variant_ctors.len() > limit {
        errors.push(Diagnostic::error(
            format!("too many struct types or enum variants used (the limit is {limit})"),
            whole_file,
        ));
    }
    let root_path: Rc<str> = Rc::from(path);

    let mut functions = Vec::with_capacity(program.functions.len() + program.globals.len());
    for f in &program.functions {
        let (func, errs) = FnGen::function(f);
        functions.push(func);
        errors.extend(errs);
    }
    let mut fn_map = HashMap::new();
    for &i in &program.root_functions {
        if let Some(f) = functions.get(i as usize) {
            // The first of several message handlers keeps the name.
            fn_map.entry(f.name.to_string()).or_insert(i);
        }
    }

    let mut globals = Vec::with_capacity(program.globals.len());
    let mut global_inits = Vec::with_capacity(program.globals.len());
    let mut exports = Vec::new();
    let mut export_slots = Vec::new();
    for (i, g) in program.globals.into_iter().enumerate() {
        let idx = u16::try_from(i).unwrap_or(u16::MAX);
        let init = match g.init {
            TGlobalInit::Default => GlobalInit::Default,
            TGlobalInit::Const(v) => GlobalInit::Const(v),
            TGlobalInit::Expr(e) => {
                let (func, errs) = FnGen::global_init(&g.name, idx, &e, &root_path);
                errors.extend(errs);
                functions.push(func);
                GlobalInit::Func(u32::try_from(functions.len() - 1).unwrap_or(u32::MAX))
            }
        };
        if g.exported {
            let default = match &init {
                GlobalInit::Const(v) => v.clone(),
                _ => g.ty.default_value(),
            };
            let first = exports.len();
            flatten_export(
                &g.name,
                &g.ty,
                &default,
                u32::try_from(i).unwrap_or(u32::MAX),
                &mut Vec::new(),
                &mut exports,
                &mut export_slots,
            );
            // Only a direct `export var x: prefab` names an asset type
            // (struct fields are resolved to plain `str`).
            if let (Some(kind), [only]) = (&g.asset, &mut exports[first..]) {
                only.asset = Some(kind.clone());
            }
        }
        global_inits.push(init);
        globals.push(GlobalInfo {
            name: g.name,
            ty: g.ty,
            mutable: g.mutable,
            exported: g.exported,
        });
    }
    if functions.len() > limit {
        errors.push(Diagnostic::error(
            format!("too many functions (the limit is {limit})"),
            whole_file,
        ));
    }

    let mut imports = Vec::with_capacity(program.imports.len());
    for key in &program.imports {
        match key {
            ImportKey::Host(id, instance) => {
                let Some(entry) = registry.entry(*id) else {
                    errors.push(Diagnostic::error(
                        "internal error: unknown host import",
                        whole_file,
                    ));
                    continue;
                };
                let (params, ret) = entry.instantiate(instance.as_ref());
                let func = match (&entry.generic, instance) {
                    (Some(generic), Some(ty)) => {
                        ImportFn::Generic(Rc::clone(&generic.func), ty.clone())
                    }
                    _ => ImportFn::Plain(Rc::clone(&entry.func)),
                };
                imports.push(HostImport {
                    name: Rc::from(entry.name.as_str()),
                    argc: params.len(),
                    ret,
                    func,
                });
            }
            ImportKey::Script(op) => {
                let Some(host) = registry.script_host() else {
                    errors.push(Diagnostic::error(
                        "internal error: script handles are not enabled",
                        whole_file,
                    ));
                    continue;
                };
                imports.push(HostImport {
                    name: Rc::from(script_import_name(op).as_str()),
                    argc: script_import_argc(op),
                    ret: op.ret.clone(),
                    func: ImportFn::Script(Rc::clone(host), Box::new(op.clone())),
                });
            }
        }
    }

    if !errors.is_empty() {
        return Err(errors);
    }

    let mut hook_table = vec![None; registry.hooks().len()];
    for (hook, func) in program.hooks {
        if let Some(slot) = hook_table.get_mut(hook as usize) {
            *slot = Some(func);
        }
    }
    let hook_names = registry
        .hooks()
        .iter()
        .enumerate()
        .map(|(i, h)| (h.name.clone(), u32::try_from(i).unwrap_or(u32::MAX)))
        .collect();

    let mut source_paths: Vec<Rc<str>> = Vec::new();
    for f in &functions {
        if !source_paths.contains(&f.path) {
            source_paths.push(Rc::clone(&f.path));
        }
    }
    let jit = crate::jit::JitState::new(functions.len());
    let uses_coroutines = functions.iter().any(|f| {
        f.code.iter().any(|i| {
            matches!(
                i,
                Instr::Wait { .. } | Instr::StartCo { .. } | Instr::CoOp { .. }
            )
        })
    });
    let module = Module {
        tests: Vec::new(),
        jit,
        source_paths: source_paths.into_boxed_slice(),
        path: root_path,
        functions,
        root_functions: program.root_functions,
        imports,
        globals,
        global_inits,
        exports,
        export_slots,
        struct_types: program.struct_types,
        variant_ctors: program.variant_ctors,
        consts: program.consts,
        enums: program.enums,
        structs: program.structs,
        message_handlers: program
            .message_handlers
            .into_iter()
            .map(|h| MessageHandler {
                func: h.func,
                ty: h.ty,
                with_sender: h.with_sender,
            })
            .collect(),
        dependencies,
        fn_map,
        hook_table,
        hook_names,
        warnings,
        interface: program.interface,
        wait_signals: program.wait_signals,
        uses_coroutines,
        named_literals: program.named_literals,
    };
    // Ahead-of-time code from a loaded library, if one has code for it.
    crate::jit::attach_aot(&module);
    Ok(module)
}

/// The name a script-handle import is shown with in errors and
/// disassembly (`health.damage`, `health.hp =`, `emit opened`).
fn script_import_name(op: &ScriptImportKey) -> String {
    let script = crate::types::ScriptType::new(&op.script);
    let s = script.name();
    match &op.op {
        ScriptOp::Valid => format!("{s}.valid"),
        ScriptOp::Get(v) => format!("{s}.{v}"),
        ScriptOp::Set(v) => format!("{s}.{v} ="),
        ScriptOp::Call(f) => format!("{s}.{f}"),
        ScriptOp::Emit(sig) => format!("{s}: emit {sig}"),
        ScriptOp::Connect {
            signal, function, ..
        } => format!("{s}.{signal}.connect({function})"),
        ScriptOp::ConnectValue { signal, .. } => format!("{s}.{signal}.connect(<function value>)"),
        ScriptOp::Disconnect {
            signal, function, ..
        } => {
            format!("{s}.{signal}.disconnect({function})")
        }
    }
}

/// Number of arguments of a script-handle import (see
/// [`crate::host::ScriptOp`]).
fn script_import_argc(op: &ScriptImportKey) -> usize {
    match &op.op {
        ScriptOp::Valid | ScriptOp::Get(_) => 1,
        ScriptOp::Set(_) | ScriptOp::Connect { .. } | ScriptOp::Disconnect { .. } => 2,
        ScriptOp::ConnectValue { .. } => 3,
        ScriptOp::Call(_) | ScriptOp::Emit(_) => 1 + op.params.len(),
    }
}

/// Lists the exported leaves of a global: the global itself, or for a
/// struct every (nested) field as `name.field`.
fn flatten_export(
    name: &str,
    ty: &Type,
    default: &Value,
    global: u32,
    path: &mut Vec<u16>,
    exports: &mut Vec<ExportInfo>,
    slots: &mut Vec<ExportSlot>,
) {
    if let (Type::Struct(st), Value::Struct(sv)) = (ty, default) {
        for (i, (f, v)) in st.fields.iter().zip(sv.fields.iter()).enumerate() {
            path.push(u16::try_from(i).unwrap_or(u16::MAX));
            flatten_export(
                &format!("{name}.{}", f.name),
                &f.ty,
                v,
                global,
                path,
                exports,
                slots,
            );
            path.pop();
        }
        return;
    }
    exports.push(ExportInfo {
        name: name.to_string(),
        ty: ty.clone(),
        default: default.clone(),
        asset: None,
    });
    slots.push(ExportSlot {
        global,
        path: path.clone().into_boxed_slice(),
    });
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
enum ConstKey {
    Int(i64),
    Float(u64),
    Str(Rc<str>),
    Vec2([u32; 2]),
    Vec3([u32; 3]),
    Quat([u32; 4]),
    Entity(u64),
}

fn const_key(v: &Value) -> Option<ConstKey> {
    Some(match v {
        Value::Int(i) => ConstKey::Int(*i),
        Value::Float(f) => ConstKey::Float(f.to_bits()),
        Value::Str(s) => ConstKey::Str(s.clone()),
        Value::Vec2(v) => ConstKey::Vec2([v.x.to_bits(), v.y.to_bits()]),
        Value::Vec3(v) => ConstKey::Vec3([v.x.to_bits(), v.y.to_bits(), v.z.to_bits()]),
        Value::Quat(q) => {
            ConstKey::Quat([q.x.to_bits(), q.y.to_bits(), q.z.to_bits(), q.w.to_bits()])
        }
        Value::Entity(e) => ConstKey::Entity(*e),
        _ => return None,
    })
}

/// A place whose sub-expressions have been evaluated into registers.
#[derive(Clone)]
enum EPlace {
    Local(Reg),
    Global(u16),
    Index {
        arr: Reg,
        idx: Reg,
    },
    /// A field of a struct held in an array (`a[i].f`): read, written and
    /// detached in place with one instruction each, without copying the
    /// element into a register.
    IndexField {
        arr: Reg,
        idx: Reg,
        field: u8,
    },
    /// `IndexField` on an array held in global `glob`, which is read by
    /// each access instead of once into a register. Only used when nothing
    /// that could reassign the global runs between the place's evaluation
    /// and its accesses (an index or right-hand side without effects).
    GlobalIndexField {
        glob: u16,
        idx: Reg,
        field: u8,
    },
    Prop {
        obj: Reg,
        getter: u16,
        setter: u16,
    },
    Comp {
        inner: Box<EPlace>,
        holder: Reg,
        comp: u8,
    },
    Field {
        inner: Box<EPlace>,
        holder: Reg,
        field: u16,
    },
    MapEntry {
        map: Reg,
        key: Reg,
    },
}

struct LoopLabels {
    breaks: Vec<usize>,
    continues: Vec<usize>,
}

struct FnGen {
    code: Vec<Instr>,
    spans: Vec<Span>,
    consts: Vec<Value>,
    const_map: HashMap<ConstKey, u16>,
    fconsts: Vec<f64>,
    fconst_map: HashMap<u64, u16>,
    iconsts: Vec<i64>,
    iconst_map: HashMap<i64, u16>,
    jump_tables: Vec<Box<[u32]>>,
    next_reg: u32,
    max_reg: u32,
    locals: HashMap<LocalId, Reg>,
    loops: Vec<LoopLabels>,
    clear: bool,
    keep_receiver: bool,
    errors: Vec<Diagnostic>,
    fn_span: Span,
    overflow_reported: bool,
    /// Names and types of the function's locals (from the checker).
    local_info: Vec<(String, Option<Type>)>,
    /// Debug records of the locals emitted so far.
    debug_locals: Vec<LocalDebug>,
    /// Indices into `debug_locals` of the locals whose scope is still open.
    open_locals: Vec<usize>,
    /// Emit fused compare-and-branch instructions (16-bit targets).
    fuse: bool,
    /// A fused jump's target did not fit in 16 bits; the function must be
    /// generated again without fusion.
    fuse_overflow: bool,
    /// Address fields of elements of global arrays directly
    /// (`EPlace::GlobalIndexField`). Off while evaluating the receiver of a
    /// `mut self` call, whose write-back sequence needs the array in a
    /// register.
    fuse_globals: bool,
}

fn narrow(v: usize) -> u16 {
    u16::try_from(v).unwrap_or(u16::MAX)
}

impl FnGen {
    fn new(fn_span: Span) -> Self {
        Self {
            code: Vec::new(),
            spans: Vec::new(),
            consts: Vec::new(),
            const_map: HashMap::new(),
            fconsts: Vec::new(),
            fconst_map: HashMap::new(),
            iconsts: Vec::new(),
            iconst_map: HashMap::new(),
            jump_tables: Vec::new(),
            next_reg: 0,
            max_reg: 0,
            locals: HashMap::new(),
            loops: Vec::new(),
            clear: false,
            keep_receiver: false,
            errors: Vec::new(),
            fn_span,
            overflow_reported: false,
            local_info: Vec::new(),
            debug_locals: Vec::new(),
            open_locals: Vec::new(),
            fuse: false,
            fuse_overflow: false,
            fuse_globals: true,
        }
    }

    /// Generates a function. Fused compare-and-branch instructions have
    /// 16-bit jump targets; in the rare function too long for them, code is
    /// generated a second time without them.
    fn function(f: &TFunction) -> (Function, Vec<Diagnostic>) {
        let fused = Self::function_with(f, true);
        if fused.fuse_overflow {
            return Self::function_with(f, false).finish_fn(f);
        }
        fused.finish_fn(f)
    }

    fn finish_fn(self, f: &TFunction) -> (Function, Vec<Diagnostic>) {
        let (mut func, errors) = self.finish(&f.name, &f.path, f.params.clone(), f.ret.clone());
        func.suspends = f.suspends;
        (func, errors)
    }

    fn function_with(f: &TFunction, fuse: bool) -> Self {
        let mut g = FnGen::new(f.span);
        g.fuse = fuse;
        g.keep_receiver = f.keep_receiver;
        g.local_info.clone_from(&f.locals);
        for (i, p) in f.params.iter().enumerate() {
            let r = g.alloc();
            let id = u32::try_from(i).unwrap_or(u32::MAX);
            g.locals.insert(id, r);
            g.open_local(id, r);
            g.clear |= p.is_heap();
        }
        g.stmts(&f.body);
        g.emit(Instr::ReturnUnit, f.span);
        g.close_locals(0);
        g
    }

    fn global_init(name: &str, idx: u16, e: &TExpr, path: &Rc<str>) -> (Function, Vec<Diagnostic>) {
        let mut g = FnGen::new(e.span);
        let r = g.expr_any(e);
        g.emit(Instr::SetGlobal { idx, src: r }, e.span);
        g.emit(Instr::ReturnUnit, e.span);
        g.finish(&format!("<init {name}>"), path, Vec::new(), Type::Unit)
    }

    fn finish(
        mut self,
        name: &str,
        path: &Rc<str>,
        params: Vec<Type>,
        ret: Type,
    ) -> (Function, Vec<Diagnostic>) {
        self.close_locals(0);
        (
            Function {
                name: Rc::from(name),
                path: Rc::clone(path),
                params,
                ret,
                num_regs: self.max_reg.max(1),
                code: self.code,
                spans: self.spans,
                consts: self.consts,
                fconsts: self.fconsts,
                iconsts: self.iconsts,
                clear_on_return: self.clear,
                keep_receiver: self.keep_receiver,
                suspends: false,
                jump_tables: self.jump_tables,
                locals: self.debug_locals,
            },
            self.errors,
        )
    }

    fn emit(&mut self, instr: Instr, span: Span) -> usize {
        self.code.push(instr);
        self.spans.push(span);
        self.code.len() - 1
    }

    fn here(&self) -> u32 {
        u32::try_from(self.code.len()).unwrap_or(u32::MAX)
    }

    fn patch(&mut self, at: usize, target: u32) {
        if let Some(t) = self.code.get_mut(at).and_then(Instr::short_target_mut) {
            match u16::try_from(target) {
                Ok(v) => *t = v,
                Err(_) => self.fuse_overflow = true,
            }
            return;
        }
        match &mut self.code[at] {
            Instr::Jump { target: t }
            | Instr::JumpIfFalse { target: t, .. }
            | Instr::JumpIfTrue { target: t, .. }
            | Instr::ForPrep { target: t, .. }
            | Instr::ForLoop { target: t, .. }
            | Instr::ForPrepStep { target: t, .. }
            | Instr::ForLoopStep { target: t, .. }
            | Instr::ForEach { target: t, .. }
            | Instr::ForMap { target: t, .. } => *t = target,
            _ => {}
        }
    }

    fn overflow(&mut self, what: &str) {
        if !self.overflow_reported {
            self.overflow_reported = true;
            self.errors.push(Diagnostic::error(
                format!("function is too large: {what}"),
                self.fn_span,
            ));
        }
    }

    fn alloc_n(&mut self, n: usize) -> Reg {
        let base = self.next_reg;
        self.next_reg = self
            .next_reg
            .saturating_add(u32::try_from(n).unwrap_or(u32::MAX));
        self.max_reg = self.max_reg.max(self.next_reg);
        if self.next_reg > u32::from(u16::MAX) {
            self.overflow("more than 65535 registers needed");
            return 0;
        }
        u16::try_from(base).unwrap_or(0)
    }

    fn alloc(&mut self) -> Reg {
        self.alloc_n(1)
    }

    fn add_const(&mut self, v: &Value) -> u16 {
        let key = const_key(v);
        if let Some(k) = &key
            && let Some(&i) = self.const_map.get(k)
        {
            return i;
        }
        if self.consts.len() >= usize::from(u16::MAX) {
            self.overflow("more than 65535 constants");
            return 0;
        }
        let i = narrow(self.consts.len());
        self.consts.push(v.clone());
        if let Some(k) = key {
            self.const_map.insert(k, i);
        }
        i
    }

    /// Starts the debug live range of local `id` (held in `reg`) at the
    /// next instruction.
    fn open_local(&mut self, id: LocalId, reg: Reg) {
        let Some((name, ty)) = self.local_info.get(id as usize) else {
            return;
        };
        self.open_locals.push(self.debug_locals.len());
        self.debug_locals.push(LocalDebug {
            name: Rc::from(name.as_str()),
            ty: ty.clone(),
            reg,
            start: self.here(),
            end: u32::MAX,
        });
    }

    /// Ends the live ranges of the locals opened since `mark` (a length of
    /// `open_locals`) at the next instruction.
    fn close_locals(&mut self, mark: usize) {
        let end = self.here();
        for i in self.open_locals.drain(mark.min(self.open_locals.len())..) {
            if let Some(l) = self.debug_locals.get_mut(i) {
                l.end = end;
            }
        }
    }

    fn local(&self, id: LocalId) -> Reg {
        self.locals.get(&id).copied().unwrap_or(0)
    }

    fn new_loop(&mut self) {
        self.loops.push(LoopLabels {
            breaks: Vec::new(),
            continues: Vec::new(),
        });
    }

    // ------------------------------------------------------------------
    // Statements
    // ------------------------------------------------------------------

    fn stmts(&mut self, stmts: &[TStmt]) {
        let mark = self.next_reg;
        let open = self.open_locals.len();
        for s in stmts {
            self.stmt(s);
        }
        self.close_locals(open);
        self.next_reg = mark;
    }

    #[allow(clippy::too_many_lines)]
    fn stmt(&mut self, s: &TStmt) {
        let mark = self.next_reg;
        let open = self.open_locals.len();
        match s {
            TStmt::Let { local, init } => {
                let r = self.alloc();
                self.locals.insert(*local, r);
                self.expr_to(init, r);
                // Visible to the debugger once initialized, until the
                // enclosing block ends.
                self.open_local(*local, r);
                // Keep the local's register allocated until the scope ends.
                self.next_reg = u32::from(r) + 1;
                return;
            }
            TStmt::Assign {
                place: place @ (TPlace::Comp { .. } | TPlace::Field { .. }),
                value,
                span,
            } => {
                // Writing one component or field reads the containing
                // value. Evaluate the right-hand side first so that side
                // effects it has on the container (`v.x = f()` where `f`
                // reassigns `v`, or a host property changed by a call) are
                // not overwritten with stale values.
                let v = self.expr_any(value);
                let ep = self.eval_place(place, *span);
                self.store(&ep, v, *span);
            }
            TStmt::Assign { place, value, span } => {
                let ep = self.eval_place(place, *span);
                if let EPlace::Local(r) = ep {
                    self.expr_to(value, r);
                } else {
                    let v = self.expr_any(value);
                    self.store(&ep, v, *span);
                }
            }
            TStmt::Compound {
                place,
                op,
                rhs,
                span,
            } => {
                // For a field or component, a right-hand side with side
                // effects runs first: the containing value is read after it,
                // so changes it makes to sibling fields (or to the array
                // holding the value) are not overwritten by a stale copy.
                let rhs_first =
                    matches!(place, TPlace::Comp { .. } | TPlace::Field { .. }) && has_effects(rhs);
                let pre = rhs_first.then(|| self.expr_any(rhs));
                let ep = self.eval_place(place, *span);
                let cur = self.load(&ep, *span);
                match pre {
                    Some(r) => self.binop(*op, cur, cur, r, *span),
                    None => self.binop_with(*op, cur, cur, rhs, *span),
                }
                if !matches!(ep, EPlace::Local(_)) {
                    self.store(&ep, cur, *span);
                }
            }
            TStmt::Expr(e) => match &e.kind {
                TExprKind::Local(_) => {}
                TExprKind::CallBuiltin(Builtin::ArrayPush, args) if args.len() == 2 => {
                    self.push_stmt(&args[0], &args[1], e.span);
                }
                _ => {
                    let _ = self.expr_any(e);
                }
            },
            TStmt::If {
                branches,
                else_block,
            } => {
                let mut end_jumps = Vec::new();
                let count = branches.len();
                for (i, (cond, body)) in branches.iter().enumerate() {
                    let skips = self.branch(cond, false);
                    self.next_reg = mark;
                    self.stmts(body);
                    let is_last = i + 1 == count && else_block.is_none();
                    if !is_last {
                        end_jumps.push(self.emit(Instr::Jump { target: 0 }, cond.span));
                    }
                    let here = self.here();
                    for j in skips {
                        self.patch(j, here);
                    }
                }
                if let Some(body) = else_block {
                    self.stmts(body);
                }
                let end = self.here();
                for j in end_jumps {
                    self.patch(j, end);
                }
            }
            TStmt::While { cond, body } => {
                // The condition is tested at the bottom, so an iteration
                // runs one conditional jump and no unconditional one.
                let entry = self.emit(Instr::Jump { target: 0 }, cond.span);
                let body_start = self.here();
                self.new_loop();
                self.stmts(body);
                let check = self.here();
                self.patch(entry, check);
                for j in self.branch(cond, true) {
                    self.patch(j, body_start);
                }
                let end = self.here();
                self.finish_loop(end, check);
            }
            TStmt::ForRange {
                var,
                start,
                end,
                step,
                body,
            } => {
                let counter = self.alloc_n(if step.is_some() { 3 } else { 2 });
                self.expr_to(start, counter);
                self.expr_to(end, counter.saturating_add(1));
                if let Some(step) = step {
                    self.expr_to(step, counter.saturating_add(2));
                }
                self.locals.insert(*var, counter);
                let prep = if step.is_some() {
                    self.emit(Instr::ForPrepStep { counter, target: 0 }, start.span)
                } else {
                    self.emit(Instr::ForPrep { counter, target: 0 }, start.span)
                };
                let body_start = self.here();
                self.open_local(*var, counter);
                self.new_loop();
                self.stmts(body);
                let cont = self.here();
                let back = if step.is_some() {
                    Instr::ForLoopStep {
                        counter,
                        target: body_start,
                    }
                } else {
                    Instr::ForLoop {
                        counter,
                        target: body_start,
                    }
                };
                self.emit(back, start.span);
                let exit = self.here();
                self.patch(prep, exit);
                self.finish_loop(exit, cont);
            }
            TStmt::ForEach {
                var,
                index,
                array,
                body,
                span,
            } => {
                let base = self.alloc_n(3);
                self.clear = true;
                self.expr_to(array, base);
                self.emit(
                    Instr::LoadInt {
                        dst: base.saturating_add(1),
                        value: 0,
                    },
                    *span,
                );
                self.locals.insert(*var, base.saturating_add(2));
                let index_reg = index.map(|i| {
                    let r = self.alloc();
                    self.locals.insert(i, r);
                    r
                });
                let top = self.here();
                let step = self.emit(Instr::ForEach { base, target: 0 }, array.span);
                if let Some(r) = index_reg {
                    // The step already advanced the cursor past the element.
                    self.emit(
                        Instr::AddIntImm {
                            dst: r,
                            a: base.saturating_add(1),
                            imm: -1,
                        },
                        *span,
                    );
                }
                self.open_local(*var, base.saturating_add(2));
                if let (Some(i), Some(r)) = (index, index_reg) {
                    self.open_local(*i, r);
                }
                self.new_loop();
                self.stmts(body);
                self.emit(Instr::Jump { target: top }, *span);
                let exit = self.here();
                self.patch(step, exit);
                self.finish_loop(exit, top);
            }
            TStmt::ForMap {
                key,
                value,
                map,
                body,
                span,
            } => {
                let base = self.alloc_n(4);
                self.clear = true;
                self.expr_to(map, base);
                // The cursor starts as `unit`, which no key can be (a
                // `false` here would be taken for the key `false`).
                let idx = self.add_const(&Value::Unit);
                self.emit(
                    Instr::LoadConst {
                        dst: base.saturating_add(1),
                        idx,
                    },
                    *span,
                );
                self.locals.insert(*key, base.saturating_add(2));
                if let Some(v) = value {
                    self.locals.insert(*v, base.saturating_add(3));
                }
                let top = self.here();
                let step = self.emit(Instr::ForMap { base, target: 0 }, map.span);
                self.open_local(*key, base.saturating_add(2));
                if let Some(v) = value {
                    self.open_local(*v, base.saturating_add(3));
                }
                self.new_loop();
                self.stmts(body);
                self.emit(Instr::Jump { target: top }, *span);
                let exit = self.here();
                self.patch(step, exit);
                self.finish_loop(exit, top);
            }
            TStmt::MatchEnum {
                value,
                arms,
                default,
                variants,
                span,
            } => self.match_enum(value, arms, default.as_deref(), *variants, *span),
            TStmt::MatchValue {
                value,
                arms,
                default,
                span,
            } => self.match_value(value, arms, default.as_deref(), *span),
            TStmt::Return(value, span) => match value {
                Some(e) => {
                    let mut r = self.expr_any(e);
                    if self.keep_receiver && r == 0 {
                        // `Return` moves its operand out of the register; a
                        // `mut fn` must keep `this` in register 0.
                        let t = self.alloc();
                        self.emit(Instr::Move { dst: t, src: 0 }, *span);
                        r = t;
                    }
                    self.emit(Instr::Return { src: r }, *span);
                }
                None => {
                    self.emit(Instr::ReturnUnit, *span);
                }
            },
            TStmt::Break(span) => {
                let j = self.emit(Instr::Jump { target: 0 }, *span);
                if let Some(l) = self.loops.last_mut() {
                    l.breaks.push(j);
                }
            }
            TStmt::Continue(span) => {
                let j = self.emit(Instr::Jump { target: 0 }, *span);
                if let Some(l) = self.loops.last_mut() {
                    l.continues.push(j);
                }
            }
            TStmt::Block(body) => self.stmts(body),
        }
        self.close_locals(open);
        self.next_reg = mark;
    }

    fn match_enum(
        &mut self,
        value: &TExpr,
        arms: &[TEnumArm],
        default: Option<&[TStmt]>,
        variants: u32,
        span: Span,
    ) {
        self.clear = true;
        let v = self.expr_any(value);
        let t = self.alloc();
        self.emit(Instr::GetTag { dst: t, src: v }, span);
        let n = variants as usize;
        let table = narrow(self.jump_tables.len());
        if self.jump_tables.len() >= usize::from(u16::MAX) {
            self.overflow("more than 65535 match statements");
        }
        self.jump_tables.push(vec![0; n].into_boxed_slice());
        self.emit(Instr::Switch { src: t, table }, span);
        let arms_mark = self.next_reg;
        let mut targets: Vec<Option<u32>> = vec![None; n];
        let mut end_jumps = Vec::new();
        for arm in arms {
            // One register per bound name, shared by all alternatives.
            let mut seen: Vec<LocalId> = Vec::new();
            for binds in &arm.bindings {
                for &(local, _) in binds {
                    if !seen.contains(&local) {
                        seen.push(local);
                        let r = self.alloc();
                        self.locals.insert(local, r);
                    }
                }
            }
            // Without bindings every tag enters the body directly; with
            // them each tag gets a prologue loading its own payload fields
            // (`A(x) | B(_, x)` read different fields) and jumping to it.
            // The last prologue falls through into the body.
            let has_bindings = arm.bindings.iter().any(|b| !b.is_empty());
            let mut prologue_jumps = Vec::new();
            for (k, &tag) in arm.tags.iter().enumerate() {
                let start = self.here();
                if has_bindings {
                    for &(local, field) in arm.bindings.get(k).map_or(&[][..], Vec::as_slice) {
                        let dst = self.local(local);
                        self.emit(Instr::GetField { dst, src: v, field }, span);
                    }
                    if k + 1 < arm.tags.len() {
                        prologue_jumps.push(self.emit(Instr::Jump { target: 0 }, span));
                    }
                }
                if let Some(slot) = targets.get_mut(tag as usize)
                    && slot.is_none()
                {
                    *slot = Some(start);
                }
            }
            let body = self.here();
            for j in prologue_jumps {
                self.patch(j, body);
            }
            let open = self.open_locals.len();
            if has_bindings {
                for &local in &seen {
                    let r = self.local(local);
                    self.open_local(local, r);
                }
            }
            self.stmts(&arm.body);
            self.close_locals(open);
            self.next_reg = arms_mark;
            end_jumps.push(self.emit(Instr::Jump { target: 0 }, span));
        }
        let default_start = self.here();
        if let Some(body) = default {
            self.stmts(body);
        }
        let end = self.here();
        for j in end_jumps {
            self.patch(j, end);
        }
        let fallback = if default.is_some() {
            default_start
        } else {
            end
        };
        if let Some(tab) = self.jump_tables.get_mut(usize::from(table)) {
            for (slot, t) in tab.iter_mut().zip(targets) {
                *slot = t.unwrap_or(fallback);
            }
        }
    }

    fn match_value(
        &mut self,
        value: &TExpr,
        arms: &[(Vec<Value>, Vec<TStmt>)],
        default: Option<&[TStmt]>,
        span: Span,
    ) {
        let v = self.expr_any(value);
        let t = self.alloc();
        let k = self.alloc();
        let mut tests: Vec<(usize, usize)> = Vec::new();
        for (i, (lits, _)) in arms.iter().enumerate() {
            for lit in lits {
                match lit {
                    Value::Int(x) if self.fuse && i16::try_from(*x).is_ok() => {
                        // Jumps to the arm if `v == imm`.
                        let imm = i16::try_from(*x).unwrap_or(0);
                        let target = 0;
                        let j = self.emit(Instr::JumpUnlessNeIntImm { a: v, imm, target }, span);
                        tests.push((i, j));
                        continue;
                    }
                    Value::Int(x) if i16::try_from(*x).is_ok() => {
                        let imm = i16::try_from(*x).unwrap_or(0);
                        self.emit(Instr::EqIntImm { dst: t, a: v, imm }, span);
                    }
                    Value::Int(_) => {
                        self.load_const(lit, k, span);
                        self.emit(Instr::EqInt { dst: t, a: v, b: k }, span);
                    }
                    other => {
                        if other.kind_name() == "str" {
                            self.clear = true;
                        }
                        self.load_const(other, k, span);
                        self.emit(Instr::Eq { dst: t, a: v, b: k }, span);
                    }
                }
                tests.push((i, self.emit(Instr::JumpIfTrue { cond: t, target: 0 }, span)));
            }
        }
        let to_default = self.emit(Instr::Jump { target: 0 }, span);
        let arms_mark = self.next_reg;
        let mut end_jumps = Vec::new();
        for (i, (_, body)) in arms.iter().enumerate() {
            let start = self.here();
            for &(arm, j) in &tests {
                if arm == i {
                    self.patch(j, start);
                }
            }
            self.stmts(body);
            self.next_reg = arms_mark;
            end_jumps.push(self.emit(Instr::Jump { target: 0 }, span));
        }
        let default_start = self.here();
        self.patch(to_default, default_start);
        if let Some(body) = default {
            self.stmts(body);
        }
        let end = self.here();
        for j in end_jumps {
            self.patch(j, end);
        }
    }

    /// Emits a conditional jump on the `bool` expression `e`. The returned
    /// jumps are taken when `e` evaluates to `when` and must be patched to
    /// the target; otherwise execution falls through. Comparisons compile to
    /// fused compare-and-branch instructions and `and`/`or`/`not` to control
    /// flow, so a condition never materializes a `bool` it only tests.
    /// Evaluation order and short-circuiting are those of the expression.
    fn branch(&mut self, e: &TExpr, when: bool) -> Vec<usize> {
        let mark = self.next_reg;
        let jumps = match &e.kind {
            TExprKind::Const(Value::Bool(b)) => {
                if *b == when {
                    vec![self.emit(Instr::Jump { target: 0 }, e.span)]
                } else {
                    Vec::new()
                }
            }
            TExprKind::Unary(UnOp::Not, inner) => self.branch(inner, !when),
            TExprKind::And(a, b) | TExprKind::Or(a, b) => {
                let is_and = matches!(e.kind, TExprKind::And(..));
                if is_and == when {
                    // `a and b` is true only if both are; `a or b` is false
                    // only if both are: `a` deciding otherwise skips `b`.
                    let skip = self.branch(a, !when);
                    let taken = self.branch(b, when);
                    let here = self.here();
                    for j in skip {
                        self.patch(j, here);
                    }
                    taken
                } else {
                    // Either operand alone decides.
                    let mut taken = self.branch(a, when);
                    taken.extend(self.branch(b, when));
                    taken
                }
            }
            TExprKind::Binary(op, a, b) if self.fuse && is_scalar_cmp(*op) => {
                self.branch_cmp(*op, a, b, when, e.span)
            }
            _ => {
                let cond = self.expr_any(e);
                let jump = if when {
                    Instr::JumpIfTrue { cond, target: 0 }
                } else {
                    Instr::JumpIfFalse { cond, target: 0 }
                };
                vec![self.emit(jump, e.span)]
            }
        };
        self.next_reg = mark;
        jumps
    }

    /// Emits a fused compare-and-branch for an `int` or `float` comparison
    /// (see [`FnGen::branch`]).
    fn branch_cmp(
        &mut self,
        op: BinOp,
        a: &TExpr,
        b: &TExpr,
        when: bool,
        span: Span,
    ) -> Vec<usize> {
        use BinOp as B;
        // A constant on the left moves to the right (as in `expr_to`).
        let (mut op, a, b) = match mirrored(op) {
            Some(m) if is_imm_candidate(a) && !is_imm_candidate(b) => (m, b, a),
            _ => (op, a, b),
        };
        let mut when = when;
        let is_int = matches!(
            op,
            B::LtInt | B::LeInt | B::GtInt | B::GeInt | B::EqInt | B::NeInt
        );
        // Integer comparisons and float `==`/`!=` are negated exactly, so
        // they always compile to "jump unless".
        if when && (is_int || matches!(op, B::EqFloat | B::NeFloat)) {
            op = negate_cmp(op);
            when = false;
        }
        let ra = self.expr_any(a);
        let target = 0;
        let float_k = match &b.kind {
            TExprKind::Const(Value::Float(v))
                if matches!(op, B::LtFloat | B::LeFloat | B::GtFloat | B::GeFloat) =>
            {
                self.add_fconst(*v)
            }
            _ => None,
        };
        let instr = match (&b.kind, float_k) {
            (TExprKind::Const(Value::Int(k)), _) if is_int && i16::try_from(*k).is_ok() => {
                let imm = i16::try_from(*k).unwrap_or(0);
                match op {
                    B::LtInt => Instr::JumpUnlessLtIntImm { a: ra, imm, target },
                    B::LeInt => Instr::JumpUnlessLeIntImm { a: ra, imm, target },
                    B::GtInt => Instr::JumpUnlessGtIntImm { a: ra, imm, target },
                    B::GeInt => Instr::JumpUnlessGeIntImm { a: ra, imm, target },
                    B::EqInt => Instr::JumpUnlessEqIntImm { a: ra, imm, target },
                    _ => Instr::JumpUnlessNeIntImm { a: ra, imm, target },
                }
            }
            (_, Some(k)) => match (op, when) {
                (B::LtFloat, false) => Instr::JumpUnlessLtFloatK { a: ra, k, target },
                (B::LeFloat, false) => Instr::JumpUnlessLeFloatK { a: ra, k, target },
                (B::GtFloat, false) => Instr::JumpUnlessGtFloatK { a: ra, k, target },
                (B::GeFloat, false) => Instr::JumpUnlessGeFloatK { a: ra, k, target },
                (B::LtFloat, true) => Instr::JumpIfLtFloatK { a: ra, k, target },
                (B::LeFloat, true) => Instr::JumpIfLeFloatK { a: ra, k, target },
                (B::GtFloat, true) => Instr::JumpIfGtFloatK { a: ra, k, target },
                _ => Instr::JumpIfGeFloatK { a: ra, k, target },
            },
            _ => {
                let rb = self.expr_any(b);
                match (op, when) {
                    (B::LtInt, _) => Instr::JumpUnlessLtInt {
                        a: ra,
                        b: rb,
                        target,
                    },
                    (B::LeInt, _) => Instr::JumpUnlessLeInt {
                        a: ra,
                        b: rb,
                        target,
                    },
                    (B::GtInt, _) => Instr::JumpUnlessLtInt {
                        a: rb,
                        b: ra,
                        target,
                    },
                    (B::GeInt, _) => Instr::JumpUnlessLeInt {
                        a: rb,
                        b: ra,
                        target,
                    },
                    (B::EqInt, _) => Instr::JumpUnlessEqInt {
                        a: ra,
                        b: rb,
                        target,
                    },
                    (B::NeInt, _) => Instr::JumpUnlessNeInt {
                        a: ra,
                        b: rb,
                        target,
                    },
                    (B::EqFloat, _) => Instr::JumpUnlessEqFloat {
                        a: ra,
                        b: rb,
                        target,
                    },
                    (B::NeFloat, _) => Instr::JumpUnlessNeFloat {
                        a: ra,
                        b: rb,
                        target,
                    },
                    (B::LtFloat, false) => Instr::JumpUnlessLtFloat {
                        a: ra,
                        b: rb,
                        target,
                    },
                    (B::LeFloat, false) => Instr::JumpUnlessLeFloat {
                        a: ra,
                        b: rb,
                        target,
                    },
                    (B::GtFloat, false) => Instr::JumpUnlessLtFloat {
                        a: rb,
                        b: ra,
                        target,
                    },
                    (B::GeFloat, false) => Instr::JumpUnlessLeFloat {
                        a: rb,
                        b: ra,
                        target,
                    },
                    (B::LtFloat, true) => Instr::JumpIfLtFloat {
                        a: ra,
                        b: rb,
                        target,
                    },
                    (B::LeFloat, true) => Instr::JumpIfLeFloat {
                        a: ra,
                        b: rb,
                        target,
                    },
                    (B::GtFloat, true) => Instr::JumpIfLtFloat {
                        a: rb,
                        b: ra,
                        target,
                    },
                    _ => Instr::JumpIfLeFloat {
                        a: rb,
                        b: ra,
                        target,
                    },
                }
            }
        };
        vec![self.emit(instr, span)]
    }

    fn finish_loop(&mut self, break_target: u32, continue_target: u32) {
        if let Some(labels) = self.loops.pop() {
            for b in labels.breaks {
                self.patch(b, break_target);
            }
            for c in labels.continues {
                self.patch(c, continue_target);
            }
        }
    }

    // ------------------------------------------------------------------
    // Places
    // ------------------------------------------------------------------

    fn eval_place(&mut self, p: &TPlace, span: Span) -> EPlace {
        match p {
            TPlace::Local(id) => EPlace::Local(self.local(*id)),
            TPlace::Global(g) => EPlace::Global(u16::try_from(*g).unwrap_or(u16::MAX)),
            TPlace::Index { array, index } => {
                let arr = self.expr_any(array);
                let idx = self.expr_any(index);
                EPlace::Index { arr, idx }
            }
            TPlace::Prop {
                object,
                getter,
                setter,
            } => {
                let obj = self.expr_any(object);
                EPlace::Prop {
                    obj,
                    getter: u16::try_from(*getter).unwrap_or(u16::MAX),
                    setter: u16::try_from(*setter).unwrap_or(u16::MAX),
                }
            }
            TPlace::Comp { inner, comp } => {
                let inner = self.eval_place(inner, span);
                let holder = self.load(&inner, span);
                EPlace::Comp {
                    inner: Box::new(inner),
                    holder,
                    comp: *comp,
                }
            }
            TPlace::Field { inner, field } => {
                if let (TPlace::Index { array, index }, Ok(field)) =
                    (&**inner, u8::try_from(*field))
                {
                    if let Some(glob) = global_array(array).filter(|_| self.fuse_globals)
                        && !has_effects(index)
                    {
                        let idx = self.expr_any(index);
                        return EPlace::GlobalIndexField { glob, idx, field };
                    }
                    let arr = self.expr_any(array);
                    let idx = self.expr_any(index);
                    return EPlace::IndexField { arr, idx, field };
                }
                let inner = self.eval_place(inner, span);
                let holder = self.load(&inner, span);
                EPlace::Field {
                    inner: Box::new(inner),
                    holder,
                    field: *field,
                }
            }
            TPlace::MapEntry { map, key } => {
                self.clear = true;
                let map = self.expr_any(map);
                let key = self.expr_any(key);
                EPlace::MapEntry { map, key }
            }
        }
    }

    /// Returns a register holding the place's current value. For locals this
    /// is the local's own register; otherwise a fresh temporary.
    fn load(&mut self, p: &EPlace, span: Span) -> Reg {
        if let EPlace::Local(r) = p {
            return *r;
        }
        let t = self.alloc();
        self.load_into(p, t, span);
        t
    }

    /// Loads the place's current value into `dst`.
    fn load_into(&mut self, p: &EPlace, dst: Reg, span: Span) {
        if !matches!(p, EPlace::Local(_)) {
            // The loaded value may be reference counted (e.g. a `str` global
            // or array element); make sure the frame is cleared on return.
            self.clear = true;
        }
        match p {
            EPlace::Local(r) => {
                if *r != dst {
                    self.emit(Instr::Move { dst, src: *r }, span);
                }
            }
            EPlace::Global(idx) => {
                self.emit(Instr::GetGlobal { dst, idx: *idx }, span);
            }
            EPlace::Index { arr, idx } => {
                self.emit(
                    Instr::GetIndex {
                        dst,
                        arr: *arr,
                        idx: *idx,
                    },
                    span,
                );
            }
            EPlace::IndexField { arr, idx, field } => {
                self.emit(
                    Instr::GetIndexField {
                        dst,
                        arr: *arr,
                        idx: *idx,
                        field: *field,
                    },
                    span,
                );
            }
            EPlace::GlobalIndexField { glob, idx, field } => {
                self.emit(
                    Instr::GetGlobalIndexField {
                        dst,
                        glob: *glob,
                        idx: *idx,
                        field: *field,
                    },
                    span,
                );
            }
            EPlace::Prop { obj, getter, .. } => {
                self.emit(Instr::Move { dst, src: *obj }, span);
                self.emit(
                    Instr::CallHost {
                        import: *getter,
                        args: dst,
                        dst,
                    },
                    span,
                );
            }
            EPlace::Comp { holder, comp, .. } => {
                self.emit(
                    Instr::GetComp {
                        dst,
                        src: *holder,
                        comp: *comp,
                    },
                    span,
                );
            }
            EPlace::Field { holder, field, .. } => {
                self.emit(
                    Instr::GetField {
                        dst,
                        src: *holder,
                        field: *field,
                    },
                    span,
                );
            }
            EPlace::MapEntry { map, key } => {
                self.emit(
                    Instr::GetMap {
                        dst,
                        map: *map,
                        key: *key,
                    },
                    span,
                );
            }
        }
    }

    /// Drops the reference the place's container holds to the place's
    /// value, so that a copy of the value loaded earlier is the only
    /// reference and can be updated in place. Must be followed by a store
    /// to the same place with no script code in between.
    fn detach(&mut self, p: &EPlace, span: Span) {
        match p {
            EPlace::Local(_) | EPlace::Prop { .. } | EPlace::Comp { .. } => {}
            EPlace::Global(idx) => {
                self.emit(Instr::ClearGlobal { idx: *idx }, span);
            }
            EPlace::Index { arr, idx } => {
                self.emit(
                    Instr::ClearIndex {
                        arr: *arr,
                        idx: *idx,
                    },
                    span,
                );
            }
            EPlace::IndexField { arr, idx, field } => {
                self.emit(
                    Instr::ClearIndexField {
                        arr: *arr,
                        idx: *idx,
                        field: *field,
                    },
                    span,
                );
            }
            EPlace::GlobalIndexField { glob, idx, field } => {
                self.emit(
                    Instr::ClearGlobalIndexField {
                        glob: *glob,
                        idx: *idx,
                        field: *field,
                    },
                    span,
                );
            }
            EPlace::MapEntry { map, key } => {
                self.emit(
                    Instr::ClearMapValue {
                        map: *map,
                        key: *key,
                    },
                    span,
                );
            }
            EPlace::Field {
                inner,
                holder,
                field,
            } => {
                self.detach(inner, span);
                self.emit(
                    Instr::ClearField {
                        dst: *holder,
                        field: *field,
                    },
                    span,
                );
            }
        }
    }

    fn store(&mut self, p: &EPlace, src: Reg, span: Span) {
        self.store_impl(p, src, false, span);
    }

    /// Stores `src` into the place. `detached` means the containers on the
    /// path were already detached (see [`FnGen::detach`]).
    fn store_impl(&mut self, p: &EPlace, src: Reg, detached: bool, span: Span) {
        match p {
            EPlace::Local(r) => {
                if *r != src {
                    self.emit(Instr::Move { dst: *r, src }, span);
                }
            }
            EPlace::Global(idx) => {
                self.emit(Instr::SetGlobal { idx: *idx, src }, span);
            }
            EPlace::Index { arr, idx } => {
                self.emit(
                    Instr::SetIndex {
                        arr: *arr,
                        idx: *idx,
                        src,
                    },
                    span,
                );
            }
            EPlace::IndexField { arr, idx, field } => {
                // Writes the field in place (copying the element only if it
                // is shared), so it needs no detaching.
                self.emit(
                    Instr::SetIndexField {
                        arr: *arr,
                        idx: *idx,
                        field: *field,
                        src,
                    },
                    span,
                );
            }
            EPlace::GlobalIndexField { glob, idx, field } => {
                self.emit(
                    Instr::SetGlobalIndexField {
                        glob: *glob,
                        idx: *idx,
                        field: *field,
                        src,
                    },
                    span,
                );
            }
            EPlace::MapEntry { map, key } => {
                self.emit(
                    Instr::SetMap {
                        map: *map,
                        key: *key,
                        src,
                    },
                    span,
                );
            }
            EPlace::Prop { obj, setter, .. } => {
                let base = self.alloc_n(2);
                self.emit(
                    Instr::Move {
                        dst: base,
                        src: *obj,
                    },
                    span,
                );
                self.emit(
                    Instr::Move {
                        dst: base.saturating_add(1),
                        src,
                    },
                    span,
                );
                self.emit(
                    Instr::CallHost {
                        import: *setter,
                        args: base,
                        dst: base,
                    },
                    span,
                );
            }
            EPlace::Comp {
                inner,
                holder,
                comp,
            } => {
                self.emit(
                    Instr::SetComp {
                        dst: *holder,
                        comp: *comp,
                        src,
                    },
                    span,
                );
                self.store_impl(inner, *holder, detached, span);
            }
            EPlace::Field {
                inner,
                holder,
                field,
            } => {
                if !detached {
                    self.detach(inner, span);
                }
                self.emit(
                    Instr::SetField {
                        dst: *holder,
                        field: *field,
                        src,
                    },
                    span,
                );
                self.store_impl(inner, *holder, true, span);
            }
        }
    }

    // ------------------------------------------------------------------
    // Expressions
    // ------------------------------------------------------------------

    /// Evaluates `e` into some register (a local's own register when `e` is
    /// a local, otherwise a new temporary that stays allocated).
    fn expr_any(&mut self, e: &TExpr) -> Reg {
        if let TExprKind::Local(id) = e.kind {
            return self.local(id);
        }
        let t = self.alloc();
        self.expr_to(e, t);
        t
    }

    /// `arr.push(item)` as a statement: both operands are read where they
    /// are, and a temporary item is moved into the array instead of copied
    /// (a copy would leave a second reference that makes the next in-place
    /// update of the element copy it).
    fn push_stmt(&mut self, arr: &TExpr, item: &TExpr, span: Span) {
        self.clear = true;
        // Reading the array from its local after the item is evaluated is
        // only equivalent to reading it first if the item cannot run code.
        let ra = if has_effects(item) {
            let t = self.alloc();
            self.expr_to(arr, t);
            t
        } else {
            self.expr_any(arr)
        };
        let take = !matches!(item.kind, TExprKind::Local(_));
        let src = self.expr_any(item);
        self.emit(Instr::ArrayPush { arr: ra, src, take }, span);
    }

    /// Evaluates the arguments into a fresh contiguous register window.
    fn args_window(&mut self, args: &[TExpr]) -> Reg {
        let base = self.alloc_n(args.len());
        for (i, a) in args.iter().enumerate() {
            self.expr_to(a, base.saturating_add(narrow(i)));
        }
        base
    }

    fn load_const(&mut self, v: &Value, dst: Reg, span: Span) {
        match v {
            Value::Int(i) if i32::try_from(*i).is_ok() => {
                let value = i32::try_from(*i).unwrap_or(0);
                self.emit(Instr::LoadInt { dst, value }, span);
            }
            Value::Bool(b) => {
                self.emit(Instr::LoadBool { dst, value: *b }, span);
            }
            other => {
                let idx = self.add_const(other);
                self.emit(Instr::LoadConst { dst, idx }, span);
            }
        }
    }

    /// Evaluates `e` into `dst`. Temporaries used along the way are released.
    #[allow(clippy::too_many_lines)]
    fn expr_to(&mut self, e: &TExpr, dst: Reg) {
        let mark = self.next_reg;
        if e.ty.is_heap() {
            self.clear = true;
        }
        let span = e.span;
        match &e.kind {
            TExprKind::Const(v) => self.load_const(v, dst, span),
            TExprKind::Local(id) => {
                let src = self.local(*id);
                if src != dst {
                    self.emit(Instr::Move { dst, src }, span);
                }
            }
            TExprKind::Global(g) => {
                let idx = u16::try_from(*g).unwrap_or(u16::MAX);
                self.emit(Instr::GetGlobal { dst, idx }, span);
            }
            TExprKind::SelfEntity => {
                self.emit(Instr::LoadSelf { dst }, span);
            }
            TExprKind::IntToFloat(inner) => {
                let src = self.expr_any(inner);
                self.emit(Instr::IntToFloat { dst, src }, span);
            }
            TExprKind::Unary(op, inner) => {
                let src = self.expr_any(inner);
                let instr = match op {
                    UnOp::NegInt => Instr::NegInt { dst, src },
                    UnOp::NegFloat => Instr::NegFloat { dst, src },
                    UnOp::NegVec2 => Instr::NegVec2 { dst, src },
                    UnOp::NegVec3 => Instr::NegVec3 { dst, src },
                    UnOp::Not => Instr::Not { dst, src },
                };
                self.emit(instr, span);
            }
            TExprKind::Binary(op, a, b) => {
                // A constant on the left of a commutative operator or a
                // comparison is moved to the right so it can become an
                // immediate operand. Constants have no side effects, so the
                // evaluation order of the other operand is unaffected.
                let (op, a, b) = match mirrored(*op) {
                    Some(m) if is_imm_candidate(a) && !is_imm_candidate(b) => (m, b, a),
                    _ => (*op, a, b),
                };
                if a.ty.is_heap() || b.ty.is_heap() {
                    self.clear = true;
                }
                let ra = self.expr_any(a);
                self.binop_with(op, dst, ra, b, span);
            }
            TExprKind::And(a, b) | TExprKind::Or(a, b) => {
                let is_and = matches!(e.kind, TExprKind::And(..));
                let t = self.alloc();
                self.expr_to(a, t);
                let j = if is_and {
                    self.emit(Instr::JumpIfFalse { cond: t, target: 0 }, span)
                } else {
                    self.emit(Instr::JumpIfTrue { cond: t, target: 0 }, span)
                };
                self.expr_to(b, t);
                let here = self.here();
                self.patch(j, here);
                if t != dst {
                    self.emit(Instr::Move { dst, src: t }, span);
                }
            }
            TExprKind::Call(func, args) => {
                let base = self.args_window(args);
                let func = u16::try_from(*func).unwrap_or(u16::MAX);
                self.emit(
                    Instr::Call {
                        func,
                        args: base,
                        dst,
                    },
                    span,
                );
            }
            TExprKind::CallMut { func, place, args } => {
                self.clear = true;
                let fuse_globals = std::mem::replace(&mut self.fuse_globals, false);
                let ep = self.eval_place(place, span);
                self.fuse_globals = fuse_globals;
                // The receiver is copied in and written back. If it lives in
                // a global, array or map, remember the containing value so a
                // change made to it during the call is detected instead of
                // being overwritten by the write-back.
                let snapshot = root_slot(&ep).map(|root| {
                    let r = self.alloc();
                    self.load_into(&root, r, span);
                    (root, r)
                });
                let base = self.alloc_n(args.len() + 1);
                let detached = place.is_local_rooted();
                // Arguments first: they may read the receiver, which is
                // moved out of a local place below.
                for (i, a) in args.iter().enumerate() {
                    self.expr_to(a, base.saturating_add(narrow(i + 1)));
                }
                match &ep {
                    // A local is invisible to the callee: move it into the
                    // window so the method updates it in place.
                    EPlace::Local(r) => {
                        self.emit(Instr::Take { dst: base, src: *r }, span);
                    }
                    _ => {
                        self.load_into(&ep, base, span);
                        if detached {
                            self.detach(&ep, span);
                        }
                    }
                }
                self.emit(
                    Instr::Call {
                        func: u16::try_from(*func).unwrap_or(u16::MAX),
                        args: base,
                        dst,
                    },
                    span,
                );
                if let Some((root, before)) = snapshot {
                    let now = self.alloc();
                    self.load_into(&root, now, span);
                    self.emit(Instr::CheckSame { a: before, b: now }, span);
                }
                self.store_impl(&ep, base, detached, span);
            }
            TExprKind::CallHost(import, args) => {
                let base = self.args_window(args);
                let import = u16::try_from(*import).unwrap_or(u16::MAX);
                self.emit(
                    Instr::CallHost {
                        import,
                        args: base,
                        dst,
                    },
                    span,
                );
            }
            TExprKind::CallBuiltin(builtin, args) => {
                if args.iter().any(|a| a.ty.is_heap()) {
                    self.clear = true;
                }
                if let [arg] = args.as_slice() {
                    let src = self.expr_any(arg);
                    self.emit(
                        Instr::CallBuiltin1 {
                            builtin: *builtin,
                            dst,
                            src,
                        },
                        span,
                    );
                    self.next_reg = mark;
                    return;
                }
                if let [a, b] = args.as_slice()
                    && builtin.plain_arity() == Some(2)
                {
                    // Reading `a` from its local after `b` ran is only the
                    // same as reading it first if `b` cannot run code.
                    let ra = if has_effects(b) {
                        let t = self.alloc();
                        self.expr_to(a, t);
                        t
                    } else {
                        self.expr_any(a)
                    };
                    let rb = self.expr_any(b);
                    self.emit(
                        Instr::CallBuiltin2 {
                            builtin: *builtin,
                            dst,
                            a: ra,
                            b: rb,
                        },
                        span,
                    );
                    self.next_reg = mark;
                    return;
                }
                if let Some((map, key, default)) = map_access(*builtin, args) {
                    // Reading the map from its local after the key (and
                    // default) ran is only the same as reading it first if
                    // they cannot run code.
                    let rm = if has_effects(key) || default.is_some_and(has_effects) {
                        let t = self.alloc();
                        self.expr_to(map, t);
                        t
                    } else {
                        self.expr_any(map)
                    };
                    let rk = self.alloc_n(1 + usize::from(default.is_some()));
                    self.expr_to(key, rk);
                    let instr = match (*builtin, default) {
                        (Builtin::MapHas, _) => Instr::MapHas {
                            dst,
                            map: rm,
                            key: rk,
                        },
                        (Builtin::MapRemove, _) => Instr::MapRemove {
                            dst,
                            map: rm,
                            key: rk,
                        },
                        _ => Instr::MapGetOr {
                            dst,
                            map: rm,
                            key: rk,
                        },
                    };
                    if let Some(default) = default {
                        // The default sits right after the key.
                        self.expr_to(default, rk + 1);
                    }
                    self.emit(instr, span);
                    self.next_reg = mark;
                    return;
                }
                let base = self.args_window(args);
                self.emit(
                    Instr::CallBuiltin {
                        builtin: *builtin,
                        args: base,
                        dst,
                    },
                    span,
                );
            }
            TExprKind::Print(args) => {
                let base = self.args_window(args);
                if args.iter().any(|a| a.ty.is_heap()) {
                    self.clear = true;
                }
                self.emit(
                    Instr::Print {
                        args: base,
                        count: narrow(args.len()),
                    },
                    span,
                );
            }
            TExprKind::Comp(inner, comp) => {
                let src = self.expr_any(inner);
                self.emit(
                    Instr::GetComp {
                        dst,
                        src,
                        comp: *comp,
                    },
                    span,
                );
            }
            TExprKind::Index(arr, idx) => {
                if let Some(glob) = global_array(arr)
                    && !has_effects(idx)
                {
                    let idx = self.expr_any(idx);
                    self.emit(Instr::GetGlobalIndex { dst, glob, idx }, span);
                    self.next_reg = mark;
                    return;
                }
                let ra = self.expr_any(arr);
                let ri = self.expr_any(idx);
                self.emit(
                    Instr::GetIndex {
                        dst,
                        arr: ra,
                        idx: ri,
                    },
                    span,
                );
            }
            TExprKind::Array(items) => {
                let start = self.args_window(items);
                self.emit(
                    Instr::NewArray {
                        dst,
                        start,
                        count: narrow(items.len()),
                    },
                    span,
                );
            }
            TExprKind::NewStruct(ty, fields) => {
                let start = self.args_window(fields);
                self.emit(
                    Instr::NewStruct {
                        dst,
                        start,
                        ty: u16::try_from(*ty).unwrap_or(u16::MAX),
                    },
                    span,
                );
            }
            TExprKind::NewVariant(ctor, _, payload) => {
                let start = self.args_window(payload);
                self.emit(
                    Instr::NewVariant {
                        dst,
                        start,
                        ctor: u16::try_from(*ctor).unwrap_or(u16::MAX),
                    },
                    span,
                );
            }
            TExprKind::Field(obj, field) => {
                self.clear = true;
                if let (TExprKind::Index(arr, idx), Ok(field)) = (&obj.kind, u8::try_from(*field)) {
                    if let Some(glob) = global_array(arr)
                        && !has_effects(idx)
                    {
                        let idx = self.expr_any(idx);
                        self.emit(
                            Instr::GetGlobalIndexField {
                                dst,
                                glob,
                                idx,
                                field,
                            },
                            span,
                        );
                        self.next_reg = mark;
                        return;
                    }
                    let arr = self.expr_any(arr);
                    let idx = self.expr_any(idx);
                    self.emit(
                        Instr::GetIndexField {
                            dst,
                            arr,
                            idx,
                            field,
                        },
                        span,
                    );
                    self.next_reg = mark;
                    return;
                }
                let src = self.expr_any(obj);
                self.emit(
                    Instr::GetField {
                        dst,
                        src,
                        field: *field,
                    },
                    span,
                );
            }
            TExprKind::NewMap(pairs) => {
                let start = self.alloc_n(pairs.len() * 2);
                for (i, (k, v)) in pairs.iter().enumerate() {
                    self.expr_to(k, start.saturating_add(narrow(2 * i)));
                    self.expr_to(v, start.saturating_add(narrow(2 * i + 1)));
                }
                self.emit(
                    Instr::NewMap {
                        dst,
                        start,
                        count: narrow(pairs.len()),
                    },
                    span,
                );
            }
            TExprKind::MapGet(map, key) => {
                self.clear = true;
                let m = self.expr_any(map);
                let k = self.expr_any(key);
                self.emit(
                    Instr::GetMap {
                        dst,
                        map: m,
                        key: k,
                    },
                    span,
                );
            }
            TExprKind::Format(parts) => {
                let start = self.args_window(parts);
                self.emit(
                    Instr::ConcatN {
                        dst,
                        start,
                        count: narrow(parts.len()),
                    },
                    span,
                );
            }
            TExprKind::Send(target, msg) => {
                self.clear = true;
                let args = self.args_window(&[(**target).clone(), (**msg).clone()]);
                self.emit(Instr::Send { args }, span);
            }
            TExprKind::Broadcast(msg) => {
                self.clear = true;
                let src = self.expr_any(msg);
                self.emit(Instr::Broadcast { src }, span);
            }
            TExprKind::Wait(kind, arg) => {
                let src = self.expr_any(arg);
                self.emit(
                    Instr::Wait {
                        kind: *kind,
                        src,
                        sig: 0,
                    },
                    span,
                );
            }
            TExprKind::WaitSignal(entity, sig) => {
                let src = self.expr_any(entity);
                let sig = u16::try_from(*sig).unwrap_or(u16::MAX);
                self.emit(
                    Instr::Wait {
                        kind: WaitKind::Signal as u8,
                        src,
                        sig,
                    },
                    span,
                );
            }
            TExprKind::WaitUntil(cond) => {
                // `while not cond { wait_frames(1) }`: the condition is
                // evaluated again after every frame.
                let top = self.here();
                let inner = self.next_reg;
                let c = self.expr_any(cond);
                let exit = self.emit(Instr::JumpIfTrue { cond: c, target: 0 }, span);
                self.next_reg = inner;
                let one = self.alloc();
                self.emit(Instr::LoadInt { dst: one, value: 1 }, span);
                self.emit(
                    Instr::Wait {
                        kind: WaitKind::Frames as u8,
                        src: one,
                        sig: 0,
                    },
                    span,
                );
                self.emit(Instr::Jump { target: top }, span);
                let end = self.here();
                self.patch(exit, end);
            }
            TExprKind::StartCo(func, args) => {
                let base = self.args_window(args);
                let func = u16::try_from(*func).unwrap_or(u16::MAX);
                self.emit(
                    Instr::StartCo {
                        func,
                        args: base,
                        dst,
                    },
                    span,
                );
            }
            TExprKind::CoOp(op, handle) => {
                let src = match handle {
                    Some(h) => self.expr_any(h),
                    None => dst,
                };
                self.emit(Instr::CoOp { op: *op, dst, src }, span);
            }
            // Consumed by the checker; an error was reported if one remains.
            TExprKind::Error | TExprKind::SignalRef(_) | TExprKind::FnRef(_) => {}
        }
        self.next_reg = mark;
    }

    fn add_fconst(&mut self, v: f64) -> Option<u16> {
        if let Some(&k) = self.fconst_map.get(&v.to_bits()) {
            return Some(k);
        }
        let k = u16::try_from(self.fconsts.len()).ok()?;
        self.fconsts.push(v);
        self.fconst_map.insert(v.to_bits(), k);
        Some(k)
    }

    fn add_iconst(&mut self, v: i64) -> Option<u16> {
        if let Some(&k) = self.iconst_map.get(&v) {
            return Some(k);
        }
        let k = u16::try_from(self.iconsts.len()).ok()?;
        self.iconsts.push(v);
        self.iconst_map.insert(v, k);
        Some(k)
    }

    /// Emits `dst = a op rhs`, using an immediate/constant-operand
    /// instruction when `rhs` is a suitable constant.
    fn binop_with(&mut self, op: BinOp, dst: Reg, a: Reg, rhs: &TExpr, span: Span) {
        if let Some(instr) = self.imm_instr(op, dst, a, rhs) {
            self.emit(instr, span);
            return;
        }
        let b = self.expr_any(rhs);
        self.binop(op, dst, a, b, span);
    }

    fn imm_instr(&mut self, op: BinOp, dst: Reg, a: Reg, rhs: &TExpr) -> Option<Instr> {
        use BinOp as B;
        match &rhs.kind {
            TExprKind::Const(Value::Int(k)) => {
                // Division by a constant 0 keeps the general instruction,
                // which raises the error.
                let pooled: Option<fn(Reg, Reg, u16) -> Instr> = match op {
                    B::MulInt => Some(|dst, a, k| Instr::MulIntK { dst, a, k }),
                    B::DivInt if *k != 0 => Some(|dst, a, k| Instr::DivIntK { dst, a, k }),
                    B::RemInt if *k != 0 => Some(|dst, a, k| Instr::RemIntK { dst, a, k }),
                    _ => None,
                };
                if let Some(make) = pooled {
                    let idx = self.add_iconst(*k)?;
                    return Some(make(dst, a, idx));
                }
                let imm = i16::try_from(*k).ok()?;
                Some(match op {
                    B::AddInt => Instr::AddIntImm { dst, a, imm },
                    B::SubInt => Instr::AddIntImm {
                        dst,
                        a,
                        imm: imm.checked_neg()?,
                    },
                    B::LtInt => Instr::LtIntImm { dst, a, imm },
                    B::LeInt => Instr::LeIntImm { dst, a, imm },
                    B::GtInt => Instr::GtIntImm { dst, a, imm },
                    B::GeInt => Instr::GeIntImm { dst, a, imm },
                    B::EqInt => Instr::EqIntImm { dst, a, imm },
                    B::NeInt => Instr::NeIntImm { dst, a, imm },
                    _ => return None,
                })
            }
            TExprKind::Const(Value::Float(v)) => {
                let make: fn(Reg, Reg, u16) -> Instr = match op {
                    B::AddFloat => |dst, a, k| Instr::AddFloatK { dst, a, k },
                    B::SubFloat => |dst, a, k| Instr::SubFloatK { dst, a, k },
                    B::MulFloat => |dst, a, k| Instr::MulFloatK { dst, a, k },
                    B::DivFloat => |dst, a, k| Instr::DivFloatK { dst, a, k },
                    B::LtFloat => |dst, a, k| Instr::LtFloatK { dst, a, k },
                    B::LeFloat => |dst, a, k| Instr::LeFloatK { dst, a, k },
                    B::GtFloat => |dst, a, k| Instr::GtFloatK { dst, a, k },
                    B::GeFloat => |dst, a, k| Instr::GeFloatK { dst, a, k },
                    B::MulVec2Float => |dst, a, k| Instr::MulVec2FloatK { dst, a, k },
                    B::DivVec2Float => |dst, a, k| Instr::DivVec2FloatK { dst, a, k },
                    B::MulVec3Float => |dst, a, k| Instr::MulVec3FloatK { dst, a, k },
                    B::DivVec3Float => |dst, a, k| Instr::DivVec3FloatK { dst, a, k },
                    _ => return None,
                };
                let k = self.add_fconst(*v)?;
                Some(make(dst, a, k))
            }
            _ => None,
        }
    }

    fn binop(&mut self, op: BinOp, dst: Reg, a: Reg, b: Reg, span: Span) {
        use BinOp as B;
        let instr = match op {
            B::AddInt => Instr::AddInt { dst, a, b },
            B::SubInt => Instr::SubInt { dst, a, b },
            B::MulInt => Instr::MulInt { dst, a, b },
            B::DivInt => Instr::DivInt { dst, a, b },
            B::RemInt => Instr::RemInt { dst, a, b },
            B::BitAndInt => Instr::BitAnd { dst, a, b },
            B::BitOrInt => Instr::BitOr { dst, a, b },
            B::BitXorInt => Instr::BitXor { dst, a, b },
            B::ShlInt => Instr::Shl { dst, a, b },
            B::ShrInt => Instr::Shr { dst, a, b },
            B::AddFloat => Instr::AddFloat { dst, a, b },
            B::SubFloat => Instr::SubFloat { dst, a, b },
            B::MulFloat => Instr::MulFloat { dst, a, b },
            B::DivFloat => Instr::DivFloat { dst, a, b },
            B::RemFloat => Instr::RemFloat { dst, a, b },
            B::LtInt => Instr::LtInt { dst, a, b },
            B::LeInt => Instr::LeInt { dst, a, b },
            B::GtInt => Instr::LtInt { dst, a: b, b: a },
            B::GeInt => Instr::LeInt { dst, a: b, b: a },
            B::EqInt => Instr::EqInt { dst, a, b },
            B::NeInt => Instr::NeInt { dst, a, b },
            B::LtFloat => Instr::LtFloat { dst, a, b },
            B::LeFloat => Instr::LeFloat { dst, a, b },
            B::GtFloat => Instr::LtFloat { dst, a: b, b: a },
            B::GeFloat => Instr::LeFloat { dst, a: b, b: a },
            B::EqFloat => Instr::EqFloat { dst, a, b },
            B::NeFloat => Instr::NeFloat { dst, a, b },
            B::Eq => Instr::Eq { dst, a, b },
            B::Ne => Instr::Ne { dst, a, b },
            B::AddVec2 => Instr::AddVec2 { dst, a, b },
            B::SubVec2 => Instr::SubVec2 { dst, a, b },
            B::MulVec2 => Instr::MulVec2 { dst, a, b },
            B::DivVec2 => Instr::DivVec2 { dst, a, b },
            B::MulVec2Float => Instr::MulVec2Float { dst, a, b },
            B::MulFloatVec2 => Instr::MulVec2Float { dst, a: b, b: a },
            B::DivVec2Float => Instr::DivVec2Float { dst, a, b },
            B::AddVec3 => Instr::AddVec3 { dst, a, b },
            B::SubVec3 => Instr::SubVec3 { dst, a, b },
            B::MulVec3 => Instr::MulVec3 { dst, a, b },
            B::DivVec3 => Instr::DivVec3 { dst, a, b },
            B::MulVec3Float => Instr::MulVec3Float { dst, a, b },
            B::MulFloatVec3 => Instr::MulVec3Float { dst, a: b, b: a },
            B::DivVec3Float => Instr::DivVec3Float { dst, a, b },
            B::MulQuat => Instr::MulQuat { dst, a, b },
            B::MulQuatVec3 => Instr::MulQuatVec3 { dst, a, b },
            B::Concat => {
                self.clear = true;
                Instr::Concat { dst, a, b }
            }
        };
        self.emit(instr, span);
    }
}

/// The global holding the array `e`, when `e` is a plain global read.
fn global_array(e: &TExpr) -> Option<u16> {
    match e.kind {
        TExprKind::Global(g) => u16::try_from(g).ok(),
        _ => None,
    }
}

/// The global, array element or map entry that (transitively) contains a
/// place, if any (locals and host properties have none).
fn root_slot(p: &EPlace) -> Option<EPlace> {
    match p {
        EPlace::Global(_) | EPlace::Index { .. } | EPlace::MapEntry { .. } => Some(p.clone()),
        EPlace::IndexField { arr, idx, .. } => Some(EPlace::Index {
            arr: *arr,
            idx: *idx,
        }),
        // Never a `mut self` receiver (`fuse_globals` is off for those), so
        // no write-back snapshot is needed.
        EPlace::GlobalIndexField { .. } => None,
        EPlace::Field { inner, .. } | EPlace::Comp { inner, .. } => root_slot(inner),
        EPlace::Local(_) | EPlace::Prop { .. } => None,
    }
}

/// The operands of a map `has`, `remove` or `get` call that have their own
/// instruction: the map, the key and, for `get`, the default.
fn map_access(builtin: Builtin, args: &[TExpr]) -> Option<(&TExpr, &TExpr, Option<&TExpr>)> {
    match (builtin, args) {
        (Builtin::MapHas | Builtin::MapRemove, [map, key]) => Some((map, key, None)),
        (Builtin::MapGet, [map, key, default]) => Some((map, key, Some(default))),
        _ => None,
    }
}

/// Returns `true` if evaluating `e` may have side effects (calls of script,
/// host or impure builtin functions, messages, `print`).
fn has_effects(e: &TExpr) -> bool {
    let any = |v: &[TExpr]| v.iter().any(has_effects);
    match &e.kind {
        TExprKind::Call(..)
        | TExprKind::CallHost(..)
        | TExprKind::CallMut { .. }
        | TExprKind::Send(..)
        | TExprKind::Broadcast(..)
        | TExprKind::Wait(..)
        | TExprKind::WaitUntil(..)
        | TExprKind::WaitSignal(..)
        | TExprKind::StartCo(..)
        | TExprKind::CoOp(..)
        | TExprKind::Print(..) => true,
        TExprKind::CallBuiltin(b, args) => !b.is_pure() || any(args),
        TExprKind::Const(_)
        | TExprKind::Local(_)
        | TExprKind::Global(_)
        | TExprKind::SelfEntity
        | TExprKind::SignalRef(_)
        | TExprKind::FnRef(_)
        | TExprKind::Error => false,
        TExprKind::IntToFloat(a)
        | TExprKind::Unary(_, a)
        | TExprKind::Comp(a, _)
        | TExprKind::Field(a, _) => has_effects(a),
        TExprKind::Binary(_, a, b)
        | TExprKind::And(a, b)
        | TExprKind::Or(a, b)
        | TExprKind::Index(a, b)
        | TExprKind::MapGet(a, b) => has_effects(a) || has_effects(b),
        TExprKind::Array(v)
        | TExprKind::NewStruct(_, v)
        | TExprKind::NewVariant(_, _, v)
        | TExprKind::Format(v) => any(v),
        TExprKind::NewMap(pairs) => pairs.iter().any(|(k, v)| has_effects(k) || has_effects(v)),
    }
}

/// For operators that can take an immediate right operand: the operator to
/// use when the operands are swapped (`k < x` becomes `x > k`).
fn mirrored(op: BinOp) -> Option<BinOp> {
    use BinOp as B;
    Some(match op {
        B::AddInt | B::MulInt | B::AddFloat | B::MulFloat | B::EqInt | B::NeInt => op,
        B::MulFloatVec2 => B::MulVec2Float,
        B::MulFloatVec3 => B::MulVec3Float,
        B::LtInt => B::GtInt,
        B::LeInt => B::GeInt,
        B::GtInt => B::LtInt,
        B::GeInt => B::LeInt,
        B::LtFloat => B::GtFloat,
        B::LeFloat => B::GeFloat,
        B::GtFloat => B::LtFloat,
        B::GeFloat => B::LeFloat,
        _ => return None,
    })
}

/// Comparisons of two `int`s or two `float`s (they have fused
/// compare-and-branch forms).
fn is_scalar_cmp(op: BinOp) -> bool {
    use BinOp as B;
    matches!(
        op,
        B::LtInt
            | B::LeInt
            | B::GtInt
            | B::GeInt
            | B::EqInt
            | B::NeInt
            | B::LtFloat
            | B::LeFloat
            | B::GtFloat
            | B::GeFloat
            | B::EqFloat
            | B::NeFloat
    )
}

/// The comparison that is true exactly when `op` is false. Exact for every
/// integer comparison and for float `==`/`!=`, but not for the float
/// orderings (`NaN < x` and `NaN >= x` are both false), which callers never
/// pass.
fn negate_cmp(op: BinOp) -> BinOp {
    use BinOp as B;
    match op {
        B::LtInt => B::GeInt,
        B::LeInt => B::GtInt,
        B::GtInt => B::LeInt,
        B::GeInt => B::LtInt,
        B::EqInt => B::NeInt,
        B::NeInt => B::EqInt,
        B::EqFloat => B::NeFloat,
        B::NeFloat => B::EqFloat,
        other => other,
    }
}

fn is_imm_candidate(e: &TExpr) -> bool {
    matches!(e.kind, TExprKind::Const(Value::Int(_) | Value::Float(_)))
}

#[cfg(test)]
mod tests {
    use crate::{HostRegistry, Module, compile};

    fn build(src: &str) -> Module<()> {
        let reg: HostRegistry<()> = HostRegistry::new();
        compile(src, "t.spark", &reg).expect("compiles")
    }

    #[test]
    fn constants_are_deduplicated() {
        let m = build("fn f(x: float) -> float { return x * 1.5 + 1.5 - (1.5 - x) * 2.5 }");
        let f = &m.functions[0];
        assert_eq!(f.consts.len(), 1, "{}", m.disassemble());
        assert_eq!(f.fconsts, vec![1.5, 2.5], "{}", m.disassemble());
    }

    #[test]
    fn constant_operands_become_immediates() {
        let m = build(
            "fn f(i: int, x: float) -> bool { let a = i + 1\n let b = i - 2\n let c = 3 < i\n let d = x * 0.5\n let e = 2.0 > x\n return c and e and a == 7 and b != 40000 and d >= 1.0 }",
        );
        let asm = m.disassemble();
        for op in [
            "AddIntImm { dst: 2, a: 0, imm: 1 }",
            "AddIntImm { dst: 3, a: 0, imm: -2 }",
            "GtIntImm { dst: 4, a: 0, imm: 3 }",
            "MulFloatK",
            "LtFloatK",
            "EqIntImm",
            "GeFloatK",
        ] {
            assert!(asm.contains(op), "missing {op} in\n{asm}");
        }
        // 40000 does not fit in an i16 immediate.
        assert!(asm.contains("NeInt {"), "{asm}");
    }

    #[test]
    fn temporaries_are_reused_across_statements() {
        let body: String = (0..200).map(|_| "    x = x * 1.5 + 2.0\n").collect();
        let m = build(&format!(
            "fn f() -> float {{\n    var x = 1.0\n{body}    return x\n}}"
        ));
        assert!(
            m.functions[0].num_regs <= 4,
            "regs: {}",
            m.functions[0].num_regs
        );
    }

    #[test]
    fn frames_with_heap_values_are_cleared_on_return() {
        let m = build(
            "fn a(x: int) -> int { return x + 1 }\nfn b() -> int { let s = \"x\"\n return s.len() }\nfn c(v: [int]) { }",
        );
        assert!(!m.functions[0].clear_on_return);
        assert!(m.functions[1].clear_on_return);
        assert!(m.functions[2].clear_on_return);
    }

    #[test]
    fn global_initializers_become_functions() {
        let m = build("var a = 1\nvar b = a + 1\nfn f() { }");
        assert_eq!(m.functions.len(), 2);
        assert_eq!(&*m.functions[1].name, "<init b>");
        assert_eq!(m.function_names().collect::<Vec<_>>(), vec!["f"]);
        assert!(m.disassemble().contains("SetGlobal"));
    }

    #[test]
    fn let_constants_are_inlined() {
        let m = build(
            "let W = 64\nlet HALF = 0.5\nlet NAME = \"w\"\nvar grid = 3\nlet DERIVED = W * 2\n\
             fn f(i: int, x: float) -> int { let a = i + W\n let b = x * HALF\n let c = W * W + DERIVED\n \
             if b > 0.0 and NAME.len() > 0 { return a + c + grid }\n return 0 }",
        );
        let asm = m.disassemble();
        let f = asm.split("fn #").find(|s| s.contains(" f(")).unwrap();
        assert!(f.contains("AddIntImm { dst: 2, a: 0, imm: 64 }"), "{f}");
        assert!(f.contains("MulFloatK"), "{f}");
        // W * W + DERIVED folds to one constant.
        assert!(f.contains("LoadInt { dst: 4, value: 4224 }"), "{f}");
        // Only the mutable global is still read at run time.
        assert_eq!(f.matches("GetGlobal").count(), 1, "{f}");
    }

    #[test]
    fn let_constants_keep_their_runtime_value() {
        use crate::{Instance, Value, Vm};
        use std::rc::Rc;
        let m = Rc::new(build(
            "let K = 2.5\nlet ARR = [1, 2]\nvar out = 0.0\nfn f() -> float { out = K * 2.0\n return out + float(ARR.len()) }",
        ));
        let mut vm = Vm::new();
        let mut inst = Instance::new(m, 0);
        inst.init_globals(&mut vm, &mut ()).unwrap();
        assert_eq!(inst.get_global("K"), Some(&Value::Float(2.5)));
        let r = inst.call(&mut vm, "f", &[], &mut ()).unwrap();
        assert_eq!(r, Value::Float(7.0));
    }

    #[test]
    fn every_function_ends_with_a_return() {
        let m = build(
            "fn f(x: int) -> int { if x > 0 { return 1 } else { return 2 } }\nfn g() { while false { } }",
        );
        for f in &m.functions {
            assert!(matches!(
                f.code.last(),
                Some(crate::bytecode::Instr::ReturnUnit | crate::bytecode::Instr::Return { .. })
            ));
            assert_eq!(f.code.len(), f.spans.len());
        }
    }
}
