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
use crate::host::{HookId, HostFn};
use crate::span::Span;
use crate::types::Type;
use crate::value::Value;
use std::collections::HashMap;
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
    /// Prints `count` values starting at `args`.
    Print {
        args: Reg,
        count: u16,
    },

    Return {
        src: Reg,
    },
    ReturnUnit,
}

/// A compiled function.
#[derive(Clone, Debug)]
pub(crate) struct Function {
    pub(crate) name: Rc<str>,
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
    /// Whether the frame may hold reference-counted values and must be
    /// cleared on return (so memory is released deterministically).
    pub(crate) clear_on_return: bool,
}

/// A host function imported by a module.
pub(crate) struct HostImport<C> {
    pub(crate) name: Rc<str>,
    pub(crate) argc: usize,
    pub(crate) ret: Type,
    pub(crate) func: HostFn<C>,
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

/// Metadata about an `export var`, for editors and serialization.
#[derive(Clone, Debug, PartialEq)]
pub struct ExportInfo {
    /// Variable name.
    pub name: String,
    /// Variable type (always [exportable](Type::is_exportable)).
    pub ty: Type,
    /// The value of the (constant) initializer, or the type default.
    pub default: Value,
}

/// A compiled script, ready to be instantiated any number of times.
///
/// A `Module` owns everything it needs to run (including clones of the host
/// function handles it imports), so it does not borrow the registry it was
/// compiled against. Share it between instances with `Rc<Module<C>>`.
pub struct Module<C> {
    pub(crate) path: Rc<str>,
    pub(crate) functions: Vec<Function>,
    /// Number of user functions (initializer functions follow them).
    pub(crate) num_user_functions: usize,
    pub(crate) imports: Vec<HostImport<C>>,
    pub(crate) globals: Vec<GlobalInfo>,
    pub(crate) global_inits: Vec<GlobalInit>,
    pub(crate) exports: Vec<ExportInfo>,
    /// Global index of each export (parallel to `exports`).
    pub(crate) export_globals: Vec<u32>,
    pub(crate) fn_map: HashMap<String, u32>,
    /// Script function implementing each registry hook (by hook id).
    pub(crate) hook_table: Vec<Option<u32>>,
    /// Name → id of every hook declared by the registry.
    pub(crate) hook_names: HashMap<String, u32>,
    pub(crate) warnings: Vec<Diagnostic>,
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

    /// Names of the script's functions in declaration order.
    pub fn function_names(&self) -> impl Iterator<Item = &str> {
        self.functions[..self.num_user_functions]
            .iter()
            .map(|f| &*f.name)
    }

    /// Returns `true` if the script defines a function with this name.
    #[must_use]
    pub fn has_function(&self, name: &str) -> bool {
        self.fn_map.contains_key(name)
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
