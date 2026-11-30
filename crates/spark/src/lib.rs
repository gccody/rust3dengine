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

pub mod ast;
mod builtins;
mod bytecode;
mod check;
mod codegen;
pub mod diagnostic;
mod host;
mod instance;
pub mod lexer;
mod meter;
pub mod parser;
mod rng;
pub mod span;
mod tir;
pub mod types;
pub mod value;
mod vm;

pub use builtins::{MAX_ARRAY_LEN, MAX_STRING_LEN};
pub use bytecode::{ExportInfo, GlobalInfo, Module};
pub use diagnostic::{Diagnostic, Severity, render_all};
pub use host::{HookDecl, HookId, HostFn, HostFnId, HostRegistry, RegistryError, StandardHooks};
pub use instance::{ExportError, Instance, MigrationReport};
pub use rng::DEFAULT_SEED;
pub use span::Span;
pub use types::Type;
pub use value::{ArrayRef, INVALID_ENTITY, Value};
pub use vm::{MAX_BUFFERED_OUTPUT, RuntimeError, TraceFrame, Vm, VmConfig};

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
/// # Errors
/// Returns the diagnostics if the source contains any error.
pub fn compile<C>(
    source: &str,
    path: &str,
    registry: &HostRegistry<C>,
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
    let (program, mut diags) = parser::parse(source);
    if diags.iter().any(Diagnostic::is_error) {
        return Err(finish_diagnostics(diags));
    }
    let (typed, check_diags) = check::check(&program, registry);
    diags.extend(check_diags);
    if diags.iter().any(Diagnostic::is_error) {
        return Err(finish_diagnostics(diags));
    }
    let warnings = finish_diagnostics(diags);
    codegen::generate(typed, registry, path, warnings).map_err(finish_diagnostics)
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
