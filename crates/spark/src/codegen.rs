//! Code generation: typed IR → register bytecode.
//!
//! Registers are allocated with a simple stack discipline: parameters occupy
//! registers `0..n`, locals are allocated in scope order and temporaries are
//! allocated above them and released after each statement. Call arguments
//! are evaluated into a contiguous window at the top of the allocation so
//! the callee's frame can start directly at the first argument (no copying).

use crate::bytecode::{
    ExportInfo, Function, GlobalInfo, GlobalInit, HostImport, Instr, Module, Reg,
};
use crate::diagnostic::Diagnostic;
use crate::host::HostRegistry;
use crate::span::Span;
use crate::tir::{
    BinOp, LocalId, TExpr, TExprKind, TFunction, TGlobalInit, TPlace, TProgram, TStmt, UnOp,
};
use crate::types::Type;
use crate::value::Value;
use std::collections::HashMap;
use std::rc::Rc;

/// Generates a module from a checked program.
pub(crate) fn generate<C>(
    program: TProgram,
    registry: &HostRegistry<C>,
    path: &str,
    warnings: Vec<Diagnostic>,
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

    let num_user = program.functions.len();
    let mut functions = Vec::with_capacity(num_user + program.globals.len());
    let mut fn_map = HashMap::new();
    for (i, f) in program.functions.iter().enumerate() {
        fn_map.insert(f.name.clone(), u32::try_from(i).unwrap_or(u32::MAX));
        let (func, errs) = FnGen::function(f);
        functions.push(func);
        errors.extend(errs);
    }

    let mut globals = Vec::with_capacity(program.globals.len());
    let mut global_inits = Vec::with_capacity(program.globals.len());
    let mut exports = Vec::new();
    let mut export_globals = Vec::new();
    for (i, g) in program.globals.into_iter().enumerate() {
        let idx = u16::try_from(i).unwrap_or(u16::MAX);
        let init = match g.init {
            TGlobalInit::Default => GlobalInit::Default,
            TGlobalInit::Const(v) => GlobalInit::Const(v),
            TGlobalInit::Expr(e) => {
                let (func, errs) = FnGen::global_init(&g.name, idx, &e);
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
            exports.push(ExportInfo {
                name: g.name.clone(),
                ty: g.ty.clone(),
                default,
            });
            export_globals.push(u32::try_from(i).unwrap_or(u32::MAX));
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
    for id in &program.imports {
        let Some(entry) = registry.entry(*id) else {
            errors.push(Diagnostic::error(
                "internal error: unknown host import",
                whole_file,
            ));
            continue;
        };
        imports.push(HostImport {
            name: Rc::from(entry.name.as_str()),
            argc: entry.params.len(),
            ret: entry.ret.clone(),
            func: Rc::clone(&entry.func),
        });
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

    Ok(Module {
        path: Rc::from(path),
        functions,
        num_user_functions: num_user,
        imports,
        globals,
        global_inits,
        exports,
        export_globals,
        fn_map,
        hook_table,
        hook_names,
        warnings,
    })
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
enum EPlace {
    Local(Reg),
    Global(u16),
    Index {
        arr: Reg,
        idx: Reg,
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
    next_reg: u32,
    max_reg: u32,
    locals: HashMap<LocalId, Reg>,
    loops: Vec<LoopLabels>,
    clear: bool,
    errors: Vec<Diagnostic>,
    fn_span: Span,
    overflow_reported: bool,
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
            next_reg: 0,
            max_reg: 0,
            locals: HashMap::new(),
            loops: Vec::new(),
            clear: false,
            errors: Vec::new(),
            fn_span,
            overflow_reported: false,
        }
    }

    fn function(f: &TFunction) -> (Function, Vec<Diagnostic>) {
        let mut g = FnGen::new(f.span);
        for (i, p) in f.params.iter().enumerate() {
            let r = g.alloc();
            g.locals.insert(u32::try_from(i).unwrap_or(u32::MAX), r);
            g.clear |= p.is_heap();
        }
        g.stmts(&f.body);
        g.emit(Instr::ReturnUnit, f.span);
        g.finish(&f.name, f.params.clone(), f.ret.clone())
    }

    fn global_init(name: &str, idx: u16, e: &TExpr) -> (Function, Vec<Diagnostic>) {
        let mut g = FnGen::new(e.span);
        let r = g.expr_any(e);
        g.emit(Instr::SetGlobal { idx, src: r }, e.span);
        g.emit(Instr::ReturnUnit, e.span);
        g.finish(&format!("<init {name}>"), Vec::new(), Type::Unit)
    }

    fn finish(self, name: &str, params: Vec<Type>, ret: Type) -> (Function, Vec<Diagnostic>) {
        (
            Function {
                name: Rc::from(name),
                params,
                ret,
                num_regs: self.max_reg.max(1),
                code: self.code,
                spans: self.spans,
                consts: self.consts,
                fconsts: self.fconsts,
                clear_on_return: self.clear,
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
        match &mut self.code[at] {
            Instr::Jump { target: t }
            | Instr::JumpIfFalse { target: t, .. }
            | Instr::JumpIfTrue { target: t, .. }
            | Instr::ForPrep { target: t, .. }
            | Instr::ForLoop { target: t, .. }
            | Instr::ForEach { target: t, .. } => *t = target,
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

    fn local(&self, id: LocalId) -> Reg {
        self.locals.get(&id).copied().unwrap_or(0)
    }

    // ------------------------------------------------------------------
    // Statements
    // ------------------------------------------------------------------

    fn stmts(&mut self, stmts: &[TStmt]) {
        let mark = self.next_reg;
        for s in stmts {
            self.stmt(s);
        }
        self.next_reg = mark;
    }

    #[allow(clippy::too_many_lines)]
    fn stmt(&mut self, s: &TStmt) {
        let mark = self.next_reg;
        match s {
            TStmt::Let { local, init } => {
                let r = self.alloc();
                self.locals.insert(*local, r);
                self.expr_to(init, r);
                // Keep the local's register allocated until the scope ends.
                self.next_reg = u32::from(r) + 1;
                return;
            }
            TStmt::Assign {
                place: place @ TPlace::Comp { .. },
                value,
                span,
            } => {
                // Writing one component reads the containing value. Evaluate
                // the right-hand side first so that side effects it has on
                // the container (`v.x = f()` where `f` reassigns `v`, or a
                // host property changed by a call) are not overwritten with
                // stale components.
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
                let ep = self.eval_place(place, *span);
                let cur = self.load(&ep, *span);
                self.binop_with(*op, cur, cur, rhs, *span);
                if !matches!(ep, EPlace::Local(_)) {
                    self.store(&ep, cur, *span);
                }
            }
            TStmt::Expr(e) => {
                if !matches!(e.kind, TExprKind::Local(_)) {
                    let _ = self.expr_any(e);
                }
            }
            TStmt::If {
                branches,
                else_block,
            } => {
                let mut end_jumps = Vec::new();
                let count = branches.len();
                for (i, (cond, body)) in branches.iter().enumerate() {
                    let c = self.expr_any(cond);
                    let skip = self.emit(Instr::JumpIfFalse { cond: c, target: 0 }, cond.span);
                    self.next_reg = mark;
                    self.stmts(body);
                    let is_last = i + 1 == count && else_block.is_none();
                    if !is_last {
                        end_jumps.push(self.emit(Instr::Jump { target: 0 }, cond.span));
                    }
                    let here = self.here();
                    self.patch(skip, here);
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
                let top = self.here();
                let c = self.expr_any(cond);
                let exit = self.emit(Instr::JumpIfFalse { cond: c, target: 0 }, cond.span);
                self.next_reg = mark;
                self.loops.push(LoopLabels {
                    breaks: Vec::new(),
                    continues: Vec::new(),
                });
                self.stmts(body);
                self.emit(Instr::Jump { target: top }, cond.span);
                let end = self.here();
                self.patch(exit, end);
                self.finish_loop(end, top);
            }
            TStmt::ForRange {
                var,
                start,
                end,
                body,
            } => {
                let counter = self.alloc_n(2);
                self.expr_to(start, counter);
                self.expr_to(end, counter.saturating_add(1));
                self.locals.insert(*var, counter);
                let prep = self.emit(Instr::ForPrep { counter, target: 0 }, start.span);
                let body_start = self.here();
                self.loops.push(LoopLabels {
                    breaks: Vec::new(),
                    continues: Vec::new(),
                });
                self.stmts(body);
                let cont = self.here();
                self.emit(
                    Instr::ForLoop {
                        counter,
                        target: body_start,
                    },
                    start.span,
                );
                let exit = self.here();
                self.patch(prep, exit);
                self.finish_loop(exit, cont);
            }
            TStmt::ForEach {
                var,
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
                let top = self.here();
                let step = self.emit(Instr::ForEach { base, target: 0 }, array.span);
                self.loops.push(LoopLabels {
                    breaks: Vec::new(),
                    continues: Vec::new(),
                });
                self.stmts(body);
                self.emit(Instr::Jump { target: top }, *span);
                let exit = self.here();
                self.patch(step, exit);
                self.finish_loop(exit, top);
            }
            TStmt::Return(value, span) => match value {
                Some(e) => {
                    let r = self.expr_any(e);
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
        self.next_reg = mark;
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
        }
    }

    /// Returns a register holding the place's current value. For locals this
    /// is the local's own register; otherwise a fresh temporary.
    fn load(&mut self, p: &EPlace, span: Span) -> Reg {
        if !matches!(p, EPlace::Local(_)) {
            // The loaded value may be reference counted (e.g. a `str` global
            // or array element); make sure the frame is cleared on return.
            self.clear = true;
        }
        match p {
            EPlace::Local(r) => *r,
            EPlace::Global(idx) => {
                let t = self.alloc();
                self.emit(Instr::GetGlobal { dst: t, idx: *idx }, span);
                t
            }
            EPlace::Index { arr, idx } => {
                let t = self.alloc();
                self.emit(
                    Instr::GetIndex {
                        dst: t,
                        arr: *arr,
                        idx: *idx,
                    },
                    span,
                );
                t
            }
            EPlace::Prop { obj, getter, .. } => {
                let t = self.alloc();
                self.emit(Instr::Move { dst: t, src: *obj }, span);
                self.emit(
                    Instr::CallHost {
                        import: *getter,
                        args: t,
                        dst: t,
                    },
                    span,
                );
                t
            }
            EPlace::Comp { holder, comp, .. } => {
                let t = self.alloc();
                self.emit(
                    Instr::GetComp {
                        dst: t,
                        src: *holder,
                        comp: *comp,
                    },
                    span,
                );
                t
            }
        }
    }

    fn store(&mut self, p: &EPlace, src: Reg, span: Span) {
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
                self.store(inner, *holder, span);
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
            TExprKind::Error => {}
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

/// For operators that can take an immediate right operand: the operator to
/// use when the operands are swapped (`k < x` becomes `x > k`).
fn mirrored(op: BinOp) -> Option<BinOp> {
    use BinOp as B;
    Some(match op {
        B::AddInt | B::AddFloat | B::MulFloat | B::EqInt | B::NeInt => op,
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
