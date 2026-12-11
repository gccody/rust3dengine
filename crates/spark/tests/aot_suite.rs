//! The JIT suite (`tests/jit.rs`) run again with ahead-of-time code: every
//! module the suite compiles is first translated to C (`spark::aot`, every
//! function the JIT's analysis accepts), built with the platform's C
//! compiler and loaded, so the modules run the library's code wherever the
//! suite expects machine code. The suite's equivalence checks then compare
//! the interpreter with the ahead-of-time tier: results, errors, stack
//! traces, instruction counts, budgets and side exits must all agree.
//! Without a C compiler on `PATH` this is the JIT suite again.

#[path = "jit.rs"]
mod suite;
