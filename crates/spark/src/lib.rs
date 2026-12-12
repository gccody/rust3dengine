//! # Spark
//!
//! Spark is the statically typed scripting language of the Ember engine.
//!
//! Source text is compiled in four stages:
//!
//! 1. [`lexer`] — text → tokens (newline-sensitive),
//! 2. [`parser`] — tokens → [`ast`] with spans and error recovery,
//! 3. type checking — static types with local inference, name resolution
//!    against the script and the [`HostRegistry`],
//! 4. code generation — register-based, **type-specialized** bytecode.
//!
//! Tools reuse stages 1–3 without generating code: [`members_at`] answers
//! "which members does the value before this `.` have?" from the checker's
//! static types (editor completion).
//!
//! The resulting [`Module`] is executed by the [`Vm`] through per-entity
//! [`Instance`]s. Values ([`Value`]) are either inline value types (numbers,
//! `vec2`, `vec3`, `quat`, entity handles) or deterministically reference
//! counted (`str`, arrays) — there is no garbage collector and therefore no
//! collection pauses.
//!
//! ```
//! use spark::{compile, HostRegistry, Instance, Type, Value, Vm};
//! use std::rc::Rc;
//!
//! struct Ctx { log: Vec<String> }
//!
//! let mut reg: HostRegistry<Ctx> = HostRegistry::new();
//! reg.function("game", "log", &[Type::Str], Type::Unit, |ctx: &mut Ctx, args: &[Value]| {
//!     ctx.log.push(args[0].as_str().unwrap_or_default().to_string());
//!     Ok(Value::Unit)
//! }).unwrap();
//! let hooks = reg.register_standard_hooks().unwrap();
//!
//! let src = "
//! export var speed: float = 2.0
//! var travelled = 0.0
//! fn on_update(dt: float) {
//!     travelled += speed * dt
//!     game.log(\"travelled \" + str(travelled))
//! }
//! ";
//! let module = Rc::new(compile(src, "mover.spark", &reg).expect("compiles"));
//! let mut vm = Vm::new();
//! let mut ctx = Ctx { log: Vec::new() };
//! let mut inst = Instance::new(module, 1);
//! inst.init_globals(&mut vm, &mut ctx).unwrap();
//! inst.call_hook_id(&mut vm, hooks.on_update, &[Value::Float(0.5)], &mut ctx).unwrap();
//! assert_eq!(ctx.log, vec!["travelled 1.0".to_string()]);
//! ```

pub mod aot;
pub mod array;
pub mod ast;
mod builtins;
mod bytecode;
mod check;
mod codegen;
pub mod coroutine;
pub mod debug;
pub mod diagnostic;
pub mod format;
mod host;
mod instance;
pub mod interface;
#[cfg(spark_jit)]
mod jit;
#[cfg(not(spark_jit))]
#[path = "jit_off.rs"]
mod jit;
pub mod lexer;
mod map;
mod meter;
mod modules;
pub mod parser;
pub mod probe;
mod rng;
pub mod span;
mod suggest;
pub mod symbols;
mod tir;
pub mod types;
pub mod value;
mod vm;
pub mod watch;

pub use builtins::{MAX_ARRAY_LEN, MAX_MAP_LEN, MAX_STRING_LEN};
pub use bytecode::{ExportInfo, GlobalInfo, JitStats, Module, TestInfo};
pub use coroutine::{CoOutcome, CoroutineInfo, MAX_COROUTINES, Wait};
pub use debug::{
    BreakpointError, CallOutcome, Debugger, PAUSED_IN_CALL, PauseReason, Resume, StackFrame,
    VarNode, Variable,
};
pub use diagnostic::{Diagnostic, Severity, render_all};
pub use host::{
    GenericFilter, GenericHostFn, HookDecl, HookId, HostFn, HostFnId, HostRegistry, NamedLiteral,
    RegistryError, ScriptCall, ScriptHostFn, ScriptOp, StandardHooks,
};
pub use instance::{Delivery, ExportError, Instance, MigrationReport};
pub use interface::{
    PublicFn, PublicVar, ScriptInterface, SignalInfo, connectable, script_interface,
};
pub use map::SparkMap;
pub use modules::{
    Dependency, ImportResolver, MAX_IMPORT_DEPTH, MAX_MODULES, MAX_TOTAL_SOURCE, ResolvedImport,
    SourceMap, source_hash,
};
pub use probe::{Member, MemberKind, MemberList, members_at};
pub use rng::DEFAULT_SEED;
pub use span::Span;
pub use suggest::did_you_mean;
pub use symbols::{Occurrence, Symbol, SymbolIndex, SymbolKey, SymbolKind, index_symbols};
pub use types::{EnumType, FieldDef, FuncType, ScriptType, StructType, Type, VariantDef};
pub use value::{
    Array, ArrayKind, ArrayRef, EnumValue, INVALID_ENTITY, MapKey, MapRef, PackedQuat, StructValue,
    Value,
};
pub use vm::{
    CallRecord, DEFAULT_MESSAGE_LIMIT, JitMode, MAX_BUFFERED_OUTPUT, MAX_CALL_RECORDS,
    MAX_PENDING_MESSAGES, Message, MessageTarget, RuntimeError, SendSite, TRACE_INNER_FRAMES,
    TRACE_OUTER_FRAMES, TraceFrame, UNSET_TARGET_WARNING, Vm, VmConfig,
};

/// Maximum number of diagnostics reported by a single compilation.
pub const MAX_DIAGNOSTICS: usize = 200;

/// Maximum size of a source file accepted by [`compile`] (8 MiB).
pub const MAX_SOURCE_LEN: usize = 8 << 20;

/// Compiles Spark source code into a [`Module`].
///
/// `path` is only used for messages. Every error the compiler can find is
/// reported: syntax errors (with recovery) first; if the file parses, all
/// type errors. On success, warnings are available from
/// [`Module::warnings`]; on failure the returned list contains errors and
/// warnings sorted by position.
///
/// Scripts compiled with this function cannot use `import`; use
/// [`compile_with_imports`] to supply imported modules.
///
/// # Errors
/// Returns the diagnostics if the source contains any error.
pub fn compile<C>(
    source: &str,
    path: &str,
    registry: &HostRegistry<C>,
) -> Result<Module<C>, Vec<Diagnostic>> {
    compile_with_imports(source, path, registry, &mut modules::NoImports)
}

/// Compiles Spark source code that may `import` other modules, whose source
/// is supplied by `resolver`.
///
/// Imported modules are type checked and compiled into the returned module
/// (see [`Module::dependencies`]). Errors inside an imported module are
/// reported at the `import` declaration that brought the module in, with
/// the module's own error locations in the notes.
///
/// # Errors
/// Returns the diagnostics if the source or an imported module contains any
/// error.
pub fn compile_with_imports<C>(
    source: &str,
    path: &str,
    registry: &HostRegistry<C>,
    resolver: &mut dyn ImportResolver,
) -> Result<Module<C>, Vec<Diagnostic>> {
    compile_with_options(source, path, registry, resolver, &CompileOptions::default())
}

/// How [`compile_with_options`] compiles.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct CompileOptions {
    /// Type check and compile the file's `test "name" { ... }` blocks
    /// (listed by [`Module::tests`]). Off, they are left out entirely, as
    /// for a game: neither checked nor compiled. Tests of imported modules
    /// are always left out.
    pub tests: bool,
}

/// [`compile_with_imports`] with options (see [`CompileOptions`]).
///
/// # Errors
/// Returns the diagnostics if the source or an imported module contains any
/// error.
pub fn compile_with_options<C>(
    source: &str,
    path: &str,
    registry: &HostRegistry<C>,
    resolver: &mut dyn ImportResolver,
    options: &CompileOptions,
) -> Result<Module<C>, Vec<Diagnostic>> {
    if source.len() > MAX_SOURCE_LEN {
        return Err(vec![Diagnostic::error(
            format!(
                "source file is too large ({} bytes; the limit is {MAX_SOURCE_LEN} bytes)",
                source.len()
            ),
            Span::new(0, 0, 1, 1),
        )]);
    }
    let (mut program, diags) = parser::parse(source);
    let tests: Vec<TestInfo> = if options.tests {
        program
            .tests()
            .map(|(name, f)| TestInfo {
                name: name.to_string(),
                function: f.name.name.clone(),
                line: f.span.line,
                col: f.span.col,
            })
            .collect()
    } else {
        program.strip_tests();
        Vec::new()
    };
    let mut graph = modules::load(path, source, program, diags, resolver);
    let interfaces = interface::extract_all(&mut graph, registry, resolver);
    if graph.has_errors() {
        return Err(finish_diagnostics(graph.into_root_diagnostics()));
    }
    let mut dependencies = graph.dependencies();
    dependencies.extend(interfaces.deps.iter().filter(|d| d.path != path).cloned());
    dependencies.sort_by(|a, b| a.path.cmp(&b.path));
    dependencies.dedup_by(|a, b| a.path == b.path);
    let (typed, unit_diags) = check::check(&graph, registry, interfaces);
    for (unit, diags) in graph.units.iter_mut().zip(unit_diags) {
        unit.diags.extend(diags);
    }
    let failed = graph.has_errors();
    let diags = graph.into_root_diagnostics();
    if failed {
        return Err(finish_diagnostics(diags));
    }
    let warnings = finish_diagnostics(diags);
    let mut module = codegen::generate(typed, registry, path, warnings, dependencies)
        .map_err(finish_diagnostics)?;
    module.tests = tests;
    Ok(module)
}

fn finish_diagnostics(mut diags: Vec<Diagnostic>) -> Vec<Diagnostic> {
    diags.sort_by_key(|d| (d.span.start, d.span.end));
    if diags.len() > MAX_DIAGNOSTICS {
        let span = diags[MAX_DIAGNOSTICS - 1].span;
        diags.truncate(MAX_DIAGNOSTICS - 1);
        diags.push(Diagnostic::error(
            format!(
                "too many errors; only the first {} are shown",
                MAX_DIAGNOSTICS - 1
            ),
            span,
        ));
    }
    diags
}
