//! The register virtual machine.
//!
//! A [`Vm`] owns one contiguous register stack and a call-frame stack that
//! are reused across calls, so steady-state execution performs no heap
//! allocation for calls. Script-to-script calls never recurse on the Rust
//! stack: the interpreter loop switches frames in place, which makes deep
//! script recursion a clean [`RuntimeError`] instead of a native stack
//! overflow.

use crate::builtins::{self, MAX_STRING_LEN, TYPE_FAULT};
use crate::bytecode::{Function, Instr, Module};
use crate::diagnostic::render_snippet;
use crate::meter::Meter;
use crate::rng::{DEFAULT_SEED, Rng};
use crate::span::Span;
use crate::value::{MapKey, StructValue, Value};
use std::collections::{BTreeMap, VecDeque};
use std::fmt;
use std::ops::Bound;
use std::rc::Rc;

/// Maximum number of messages a [`Vm`] keeps queued until the host drains
/// them with [`Vm::take_messages`]. Sending beyond it is a runtime error.
pub const MAX_PENDING_MESSAGES: usize = 65_536;

/// Who receives a [`Message`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum MessageTarget {
    /// One entity (`target.send(value)`).
    Entity(u64),
    /// Every instance whose handler accepts the value (`broadcast(value)`).
    Broadcast,
}

/// A message queued by `send` or `broadcast` (see
/// [`HostRegistry::enable_messages`](crate::HostRegistry::enable_messages)).
#[derive(Clone, Debug, PartialEq)]
pub struct Message {
    /// The `self` entity of the instance that sent the message.
    pub sender: u64,
    /// The receiver(s).
    pub target: MessageTarget,
    /// The message value (a deep copy: it shares no mutable state with the
    /// sender).
    pub value: Value,
}

/// Limits applied to every top-level call into the VM.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct VmConfig {
    /// Maximum number of instructions a single top-level call (hook,
    /// function or initializer) may execute; `None` means unlimited.
    /// Exceeding it raises "instruction budget exceeded", which protects the
    /// editor from scripts stuck in infinite loops.
    pub instruction_budget: Option<u64>,
    /// Maximum script call depth.
    pub max_call_depth: usize,
    /// Maximum number of registers on the register stack.
    pub max_registers: usize,
    /// Maximum number of bytes a single top-level call (or one
    /// `init_globals`/`migrate` batch) may allocate for strings and arrays;
    /// `None` means unlimited. Exceeding it raises "memory limit exceeded".
    pub max_allocation_bytes: Option<u64>,
}

/// Default for [`Vm::set_message_limit`].
pub const DEFAULT_MESSAGE_LIMIT: u32 = 1024;

impl Default for VmConfig {
    fn default() -> Self {
        Self {
            instruction_budget: Some(10_000_000),
            max_call_depth: 1024,
            max_registers: 1 << 20,
            max_allocation_bytes: Some(256 << 20),
        }
    }
}

/// Maximum number of bytes of `print` output a [`Vm`] buffers while no print
/// handler is installed. When exceeded, the oldest lines are dropped (and
/// [`Vm::take_output`] reports how many).
pub const MAX_BUFFERED_OUTPUT: usize = 4 << 20;

/// Bounded buffer of `print` lines.
#[derive(Debug, Default)]
struct OutputBuffer {
    lines: VecDeque<String>,
    bytes: usize,
    dropped: u64,
}

impl OutputBuffer {
    fn push(&mut self, mut line: String) {
        if line.len() > MAX_BUFFERED_OUTPUT {
            let mut cut = MAX_BUFFERED_OUTPUT - 16;
            while !line.is_char_boundary(cut) {
                cut -= 1;
            }
            line.truncate(cut);
            line.push_str(" [truncated]");
        }
        while self.bytes + line.len() > MAX_BUFFERED_OUTPUT {
            let Some(old) = self.lines.pop_front() else {
                break;
            };
            self.bytes -= old.len();
            self.dropped += 1;
        }
        self.bytes += line.len();
        self.lines.push_back(line);
    }

    fn take(&mut self) -> Vec<String> {
        let mut out = Vec::with_capacity(self.lines.len() + 1);
        if self.dropped > 0 {
            out.push(format!(
                "[spark: {} earlier output line(s) were dropped because the output buffer was full]",
                self.dropped
            ));
        }
        out.extend(self.lines.drain(..));
        self.bytes = 0;
        self.dropped = 0;
        out
    }
}

/// One entry of a runtime stack trace (innermost first).
///
/// Deep traces (a runaway recursion) keep their innermost
/// [`TRACE_INNER_FRAMES`] and outermost [`TRACE_OUTER_FRAMES`] frames; one
/// marker frame with an empty `path` and line 0 stands for the frames in
/// between (`function` reads `"... 992 frames omitted ..."`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TraceFrame {
    /// Script function name (`util.lerp` for imported functions,
    /// `Point.length` for methods).
    pub function: String,
    /// Path of the file the function was compiled from.
    pub path: String,
    /// 1-based line of the active instruction in that function.
    pub line: u32,
    /// 1-based column of the active instruction in that function.
    pub col: u32,
}

/// Innermost frames kept in a [`RuntimeError`] trace.
pub const TRACE_INNER_FRAMES: usize = 24;
/// Outermost frames kept in a [`RuntimeError`] trace.
pub const TRACE_OUTER_FRAMES: usize = 8;

impl TraceFrame {
    /// `true` for the marker that stands for omitted frames.
    #[must_use]
    pub fn is_omission(&self) -> bool {
        self.path.is_empty() && self.line == 0
    }
}

impl fmt::Display for TraceFrame {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if self.is_omission() {
            write!(f, "{}", self.function)
        } else {
            write!(
                f,
                "at {} ({}:{}:{})",
                self.function, self.path, self.line, self.col
            )
        }
    }
}

/// A runtime fault raised by a script (or by a host function it called).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RuntimeError {
    /// What went wrong.
    pub message: String,
    /// Path of the file `span` refers to: the script module, or the
    /// imported module whose function faulted.
    pub path: String,
    /// Location of the faulting instruction, if execution had started.
    pub span: Option<Span>,
    /// Call stack at the time of the fault, innermost frame first.
    pub trace: Vec<TraceFrame>,
}

impl RuntimeError {
    /// Creates an error that is not tied to a source location (e.g. invalid
    /// arguments passed by the host).
    #[must_use]
    pub fn new(message: impl Into<String>, path: &str) -> Self {
        Self {
            message: message.into(),
            path: path.to_string(),
            span: None,
            trace: Vec::new(),
        }
    }

    /// 1-based line of the fault (0 if unknown).
    #[must_use]
    pub fn line(&self) -> u32 {
        self.span.map_or(0, |s| s.line)
    }

    /// 1-based column of the fault (0 if unknown).
    #[must_use]
    pub fn col(&self) -> u32 {
        self.span.map_or(0, |s| s.col)
    }

    /// Renders the error with a source snippet and the stack trace.
    #[must_use]
    pub fn render(&self, source: &str) -> String {
        let mut out = match self.span {
            Some(span) => render_snippet(
                "runtime error",
                &self.message,
                span,
                &[],
                source,
                &self.path,
            ),
            None => format!("runtime error: {}\n", self.message),
        };
        for frame in &self.trace {
            out.push_str(&format!("    {frame}\n"));
        }
        out
    }
}

impl fmt::Display for RuntimeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self.span {
            Some(span) => write!(
                f,
                "runtime error: {} at {}:{}:{}",
                self.message, self.path, span.line, span.col
            )?,
            None => write!(f, "runtime error: {} in {}", self.message, self.path)?,
        }
        for frame in &self.trace {
            write!(f, "\n    {frame}")?;
        }
        Ok(())
    }
}

impl std::error::Error for RuntimeError {}

#[derive(Clone, Copy, Debug)]
struct Frame {
    func: u32,
    pc: u32,
    base: u32,
    ret: u32,
}

/// The Spark virtual machine: register stack, call frames, RNG, output sink
/// and execution limits. One `Vm` can run any number of modules and
/// instances (one call at a time).
pub struct Vm {
    regs: Vec<Value>,
    frames: Vec<Frame>,
    config: VmConfig,
    rng: Rng,
    print_handler: Option<Box<dyn FnMut(&str)>>,
    output: OutputBuffer,
    last_instructions: u64,
    outbox: Vec<Message>,
    message_limit: u32,
}

impl fmt::Debug for Vm {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Vm")
            .field("config", &self.config)
            .field("registers", &self.regs.len())
            .field("has_print_handler", &self.print_handler.is_some())
            .field("buffered_output", &self.output.lines.len())
            .field("pending_messages", &self.outbox.len())
            .finish_non_exhaustive()
    }
}

impl Default for Vm {
    fn default() -> Self {
        Self::new()
    }
}

impl Vm {
    /// Creates a VM with [`VmConfig::default`] limits.
    #[must_use]
    pub fn new() -> Self {
        Self::with_config(VmConfig::default())
    }

    /// Creates a VM with custom limits.
    #[must_use]
    pub fn with_config(config: VmConfig) -> Self {
        Self {
            regs: Vec::with_capacity(256),
            frames: Vec::with_capacity(64),
            config,
            rng: Rng::new(DEFAULT_SEED),
            print_handler: None,
            output: OutputBuffer::default(),
            last_instructions: 0,
            outbox: Vec::new(),
            message_limit: DEFAULT_MESSAGE_LIMIT,
        }
    }

    /// Sets the maximum number of messages (`send`/`broadcast`) a single
    /// top-level call may queue (default [`DEFAULT_MESSAGE_LIMIT`]).
    /// Exceeding it raises "message limit exceeded".
    pub fn set_message_limit(&mut self, limit: u32) {
        self.message_limit = limit;
    }

    /// The per-call message limit (see [`Vm::set_message_limit`]).
    #[must_use]
    pub fn message_limit(&self) -> u32 {
        self.message_limit
    }

    /// Takes the messages queued by `send`/`broadcast` since the last call,
    /// in the order they were sent.
    pub fn take_messages(&mut self) -> Vec<Message> {
        std::mem::take(&mut self.outbox)
    }

    /// Number of queued messages.
    #[must_use]
    pub fn pending_messages(&self) -> usize {
        self.outbox.len()
    }

    /// Current limits.
    #[must_use]
    pub fn config(&self) -> &VmConfig {
        &self.config
    }

    /// Mutable access to the limits.
    pub fn config_mut(&mut self) -> &mut VmConfig {
        &mut self.config
    }

    /// Reseeds the random number generator used by `math.random*`.
    pub fn seed(&mut self, seed: u64) {
        self.rng = Rng::new(seed);
    }

    /// Routes `print(...)` output to `handler` (e.g. the engine's log).
    pub fn set_print_handler(&mut self, handler: impl FnMut(&str) + 'static) {
        self.print_handler = Some(Box::new(handler));
    }

    /// Removes the print handler; output is buffered again (see
    /// [`Vm::take_output`]).
    pub fn clear_print_handler(&mut self) {
        self.print_handler = None;
    }

    /// Takes the buffered `print` output (only collected while no print
    /// handler is installed). At most [`MAX_BUFFERED_OUTPUT`] bytes are
    /// kept; if older lines had to be dropped, the first returned line says
    /// how many.
    pub fn take_output(&mut self) -> Vec<String> {
        self.output.take()
    }

    /// A fresh meter with this VM's limits.
    pub(crate) fn new_meter(&self) -> Meter {
        Meter::new(&self.config, self.message_limit)
    }

    /// Number of instructions executed by the most recent top-level call.
    #[must_use]
    pub fn last_instruction_count(&self) -> u64 {
        self.last_instructions
    }

    /// Runs function `func` of `module` to completion.
    ///
    /// The caller guarantees that `args` match the function's parameter
    /// types (the [`Instance`](crate::Instance) API validates them).
    pub(crate) fn execute<C>(
        &mut self,
        module: &Module<C>,
        globals: &mut [Value],
        self_entity: u64,
        func: u32,
        args: &[Value],
        ctx: &mut C,
    ) -> Result<Value, RuntimeError> {
        let mut meter = self.new_meter();
        self.execute_metered(module, globals, self_entity, func, args, ctx, &mut meter)
    }

    /// Like [`Vm::execute`], but charges instructions and allocations to
    /// `meter`, so several calls can share one budget.
    #[allow(
        clippy::too_many_lines,
        clippy::cast_possible_truncation,
        clippy::too_many_arguments
    )]
    pub(crate) fn execute_metered<C>(
        &mut self,
        module: &Module<C>,
        globals: &mut [Value],
        self_entity: u64,
        func: u32,
        args: &[Value],
        ctx: &mut C,
        meter: &mut Meter,
    ) -> Result<Value, RuntimeError> {
        let Vm {
            regs: regs_vec,
            frames,
            config,
            rng,
            print_handler,
            output,
            last_instructions,
            outbox,
            message_limit: _,
        } = self;
        frames.clear();
        let max_depth = config.max_call_depth.max(1);
        // Frame bookkeeping stores register indices as `u32`.
        let max_regs = config.max_registers.min(u32::MAX as usize);
        let mut budget = meter.fuel;
        // Set while a container slot is emptied for an in-place update
        // (`ClearGlobal`/`ClearIndex`/`ClearMapValue`) until the updated
        // value is written back (`SetGlobal`/`SetIndex`/`SetMap`). Faults
        // must not happen in that window — the slot would keep `unit` — so
        // the instruction budget may overrun by the few instructions of the
        // write-back sequence, and allocation faults are deferred to its
        // end.
        let mut critical = false;
        let mut deferred: Option<String> = None;

        let Some(mut f) = module.functions.get(func as usize) else {
            return Err(RuntimeError::new(
                format!("internal error: function #{func} does not exist"),
                &module.path,
            ));
        };
        if f.num_regs as usize > max_regs {
            return Err(RuntimeError::new(
                "stack overflow: register stack exhausted",
                &module.path,
            ));
        }
        if regs_vec.len() < f.num_regs as usize {
            regs_vec.resize(f.num_regs as usize, Value::Unit);
        }
        // Work on a slice so the optimizer can keep its pointer and length
        // in registers (stores into a `Vec`'s buffer could otherwise alias
        // the `Vec` header and force reloads after every write).
        let mut regs: &mut [Value] = regs_vec.as_mut_slice();
        for (slot, a) in regs.iter_mut().zip(args) {
            slot.clone_from(a);
        }
        let mut cur = func;
        let mut base = 0usize;
        let mut pc = 0usize;
        let mut code: &[Instr] = &f.code;

        // Raises a runtime error at the current instruction. The work is done
        // in a cold, out-of-line function to keep the dispatch loop small.
        macro_rules! fault {
            ($msg:expr) => {{
                meter.fuel = budget;
                *last_instructions = meter.used();
                return Err(raise(module, regs_vec, frames, cur, pc, $msg));
            }};
        }
        // Runs a fallible metered operation, keeping the local instruction
        // counter in sync with `meter`.
        macro_rules! metered {
            ($e:expr) => {{
                meter.fuel = budget;
                let result = $e;
                budget = meter.fuel;
                match result {
                    Ok(v) => v,
                    Err(e) => fault!(e),
                }
            }};
        }
        // Ends a write-back sequence (see `critical`), raising a deferred
        // fault now that the slot holds a value again.
        macro_rules! end_critical {
            () => {{
                if critical {
                    critical = false;
                    if let Some(e) = deferred.take() {
                        fault!(e);
                    }
                }
            }};
        }
        // Charges a copy-on-write clone of `n` slots; inside a write-back
        // sequence the fault is deferred to its end.
        macro_rules! charge_cow {
            ($n:expr) => {{
                meter.fuel = budget;
                let r = meter.alloc($n * size_of::<Value>());
                budget = meter.fuel;
                if let Err(e) = r {
                    if critical {
                        deferred.get_or_insert(e);
                    } else {
                        fault!(e);
                    }
                }
            }};
        }
        macro_rules! reg {
            ($r:expr) => {
                regs[base + $r as usize]
            };
        }
        // Typed binary operation: both operands must hold the given variants.
        macro_rules! bin {
            ($dst:expr, $a:expr, $b:expr, $A:ident, $B:ident, |$x:ident, $y:ident| $out:expr) => {{
                let v = match (&reg!($a), &reg!($b)) {
                    (Value::$A($x), Value::$B($y)) => {
                        let ($x, $y) = (*$x, *$y);
                        Some($out)
                    }
                    _ => None,
                };
                match v {
                    Some(v) => reg!($dst) = v,
                    None => fault!(TYPE_FAULT),
                }
            }};
        }
        macro_rules! un {
            ($dst:expr, $src:expr, $A:ident, |$x:ident| $out:expr) => {{
                let v = match &reg!($src) {
                    Value::$A($x) => {
                        let $x = *$x;
                        Some($out)
                    }
                    _ => None,
                };
                match v {
                    Some(v) => reg!($dst) = v,
                    None => fault!(TYPE_FAULT),
                }
            }};
        }

        // Float operation with a constant from the function's float pool.
        macro_rules! fk {
            ($dst:expr, $a:expr, $k:expr, |$x:ident, $c:ident| $out:expr) => {{
                let Some(&$c) = f.fconsts.get($k as usize) else {
                    fault!("internal error: invalid constant index");
                };
                un!($dst, $a, Float, |$x| $out)
            }};
        }

        loop {
            let Some(&instr) = code.get(pc) else {
                fault!("internal error: execution ran past the end of a function");
            };
            if budget == 0 {
                if !critical {
                    fault!(meter.budget_message());
                }
            } else {
                budget -= 1;
            }
            pc += 1;

            match instr {
                Instr::Move { dst, src } => {
                    let v = reg!(src).clone();
                    reg!(dst) = v;
                }
                Instr::LoadInt { dst, value } => reg!(dst) = Value::Int(i64::from(value)),
                Instr::LoadBool { dst, value } => reg!(dst) = Value::Bool(value),
                Instr::LoadConst { dst, idx } => match f.consts.get(idx as usize) {
                    Some(v) => reg!(dst) = v.clone(),
                    None => fault!("internal error: invalid constant index"),
                },
                Instr::LoadSelf { dst } => reg!(dst) = Value::Entity(self_entity),
                Instr::GetGlobal { dst, idx } => match globals.get(idx as usize) {
                    Some(v) => reg!(dst) = v.clone(),
                    None => fault!("internal error: invalid global index"),
                },
                Instr::SetGlobal { idx, src } => {
                    let v = reg!(src).clone();
                    match globals.get_mut(idx as usize) {
                        Some(slot) => *slot = v,
                        None => fault!("internal error: invalid global index"),
                    }
                    end_critical!();
                }

                #[allow(clippy::cast_precision_loss)]
                Instr::IntToFloat { dst, src } => un!(dst, src, Int, |x| Value::Float(x as f64)),
                Instr::Not { dst, src } => un!(dst, src, Bool, |x| Value::Bool(!x)),
                Instr::NegInt { dst, src } => un!(dst, src, Int, |x| Value::Int(x.wrapping_neg())),
                Instr::NegFloat { dst, src } => un!(dst, src, Float, |x| Value::Float(-x)),
                Instr::NegVec2 { dst, src } => un!(dst, src, Vec2, |x| Value::Vec2(-x)),
                Instr::NegVec3 { dst, src } => un!(dst, src, Vec3, |x| Value::Vec3(-x)),

                Instr::AddInt { dst, a, b } => {
                    bin!(dst, a, b, Int, Int, |x, y| Value::Int(x.wrapping_add(y)));
                }
                Instr::SubInt { dst, a, b } => {
                    bin!(dst, a, b, Int, Int, |x, y| Value::Int(x.wrapping_sub(y)));
                }
                Instr::MulInt { dst, a, b } => {
                    bin!(dst, a, b, Int, Int, |x, y| Value::Int(x.wrapping_mul(y)));
                }
                Instr::BitAnd { dst, a, b } => {
                    bin!(dst, a, b, Int, Int, |x, y| Value::Int(x & y));
                }
                Instr::BitOr { dst, a, b } => {
                    bin!(dst, a, b, Int, Int, |x, y| Value::Int(x | y));
                }
                Instr::BitXor { dst, a, b } => {
                    bin!(dst, a, b, Int, Int, |x, y| Value::Int(x ^ y));
                }
                Instr::Shl { dst, a, b } | Instr::Shr { dst, a, b } => {
                    let left = matches!(instr, Instr::Shl { .. });
                    let (x, y) = match (&reg!(a), &reg!(b)) {
                        (Value::Int(x), Value::Int(y)) => (*x, *y),
                        _ => fault!(TYPE_FAULT),
                    };
                    let Some(n) = u32::try_from(y).ok().filter(|n| *n < 64) else {
                        fault!(format!(
                            "shift count {y} out of range (it must be between 0 and 63)"
                        ));
                    };
                    reg!(dst) = Value::Int(if left { x << n } else { x >> n });
                }
                Instr::DivInt { dst, a, b } | Instr::RemInt { dst, a, b } => {
                    let is_div = matches!(instr, Instr::DivInt { .. });
                    let (x, y) = match (&reg!(a), &reg!(b)) {
                        (Value::Int(x), Value::Int(y)) => (*x, *y),
                        _ => fault!(TYPE_FAULT),
                    };
                    if y == 0 {
                        fault!(if is_div {
                            "integer division by zero"
                        } else {
                            "integer remainder by zero"
                        });
                    }
                    reg!(dst) = Value::Int(if is_div {
                        x.wrapping_div(y)
                    } else {
                        x.wrapping_rem(y)
                    });
                }
                Instr::AddFloat { dst, a, b } => {
                    bin!(dst, a, b, Float, Float, |x, y| Value::Float(x + y))
                }
                Instr::SubFloat { dst, a, b } => {
                    bin!(dst, a, b, Float, Float, |x, y| Value::Float(x - y))
                }
                Instr::MulFloat { dst, a, b } => {
                    bin!(dst, a, b, Float, Float, |x, y| Value::Float(x * y))
                }
                Instr::DivFloat { dst, a, b } => {
                    bin!(dst, a, b, Float, Float, |x, y| Value::Float(x / y))
                }
                Instr::RemFloat { dst, a, b } => {
                    bin!(dst, a, b, Float, Float, |x, y| Value::Float(x % y))
                }

                Instr::LtInt { dst, a, b } => bin!(dst, a, b, Int, Int, |x, y| Value::Bool(x < y)),
                Instr::LeInt { dst, a, b } => bin!(dst, a, b, Int, Int, |x, y| Value::Bool(x <= y)),
                Instr::EqInt { dst, a, b } => bin!(dst, a, b, Int, Int, |x, y| Value::Bool(x == y)),
                Instr::NeInt { dst, a, b } => bin!(dst, a, b, Int, Int, |x, y| Value::Bool(x != y)),
                Instr::LtFloat { dst, a, b } => {
                    bin!(dst, a, b, Float, Float, |x, y| Value::Bool(x < y))
                }
                Instr::LeFloat { dst, a, b } => {
                    bin!(dst, a, b, Float, Float, |x, y| Value::Bool(x <= y))
                }
                #[allow(clippy::float_cmp)]
                Instr::EqFloat { dst, a, b } => {
                    bin!(dst, a, b, Float, Float, |x, y| Value::Bool(x == y))
                }
                #[allow(clippy::float_cmp)]
                Instr::NeFloat { dst, a, b } => {
                    bin!(dst, a, b, Float, Float, |x, y| Value::Bool(x != y))
                }
                Instr::Eq { dst, a, b } | Instr::Ne { dst, a, b } => {
                    // String and struct comparisons are linear in the size
                    // of the operands; the work is charged as it is done.
                    let equal = match (&reg!(a), &reg!(b)) {
                        (Value::Str(x), Value::Str(y)) => {
                            let work = x.len().min(y.len());
                            metered!(meter.charge_work(work));
                            x == y
                        }
                        (x @ (Value::Struct(_) | Value::Enum(_)), y) => {
                            metered!(meter.compare(x, y))
                        }
                        (x, y) => x == y,
                    };
                    reg!(dst) = Value::Bool(equal == matches!(instr, Instr::Eq { .. }));
                }

                Instr::AddVec2 { dst, a, b } => {
                    bin!(dst, a, b, Vec2, Vec2, |x, y| Value::Vec2(x + y))
                }
                Instr::SubVec2 { dst, a, b } => {
                    bin!(dst, a, b, Vec2, Vec2, |x, y| Value::Vec2(x - y))
                }
                Instr::MulVec2 { dst, a, b } => {
                    bin!(dst, a, b, Vec2, Vec2, |x, y| Value::Vec2(x * y))
                }
                Instr::DivVec2 { dst, a, b } => {
                    bin!(dst, a, b, Vec2, Vec2, |x, y| Value::Vec2(x / y))
                }
                Instr::MulVec2Float { dst, a, b } => {
                    bin!(dst, a, b, Vec2, Float, |x, y| Value::Vec2(x * (y as f32)));
                }
                Instr::DivVec2Float { dst, a, b } => {
                    bin!(dst, a, b, Vec2, Float, |x, y| Value::Vec2(x / (y as f32)));
                }
                Instr::AddVec3 { dst, a, b } => {
                    bin!(dst, a, b, Vec3, Vec3, |x, y| Value::Vec3(x + y))
                }
                Instr::SubVec3 { dst, a, b } => {
                    bin!(dst, a, b, Vec3, Vec3, |x, y| Value::Vec3(x - y))
                }
                Instr::MulVec3 { dst, a, b } => {
                    bin!(dst, a, b, Vec3, Vec3, |x, y| Value::Vec3(x * y))
                }
                Instr::DivVec3 { dst, a, b } => {
                    bin!(dst, a, b, Vec3, Vec3, |x, y| Value::Vec3(x / y))
                }
                Instr::MulVec3Float { dst, a, b } => {
                    bin!(dst, a, b, Vec3, Float, |x, y| Value::Vec3(x * (y as f32)));
                }
                Instr::DivVec3Float { dst, a, b } => {
                    bin!(dst, a, b, Vec3, Float, |x, y| Value::Vec3(x / (y as f32)));
                }
                Instr::MulQuat { dst, a, b } => {
                    bin!(dst, a, b, Quat, Quat, |x, y| Value::Quat(x * y))
                }
                Instr::MulQuatVec3 { dst, a, b } => {
                    bin!(dst, a, b, Quat, Vec3, |x, y| Value::Vec3(x * y));
                }
                Instr::Concat { dst, a, b } => {
                    let joined = match (&reg!(a), &reg!(b)) {
                        (Value::Str(x), Value::Str(y)) => {
                            let len = x.len() + y.len();
                            if len > MAX_STRING_LEN {
                                Err(format!(
                                    "string too large ({len} bytes; the limit is {MAX_STRING_LEN})"
                                ))
                            } else if let Err(e) = {
                                meter.fuel = budget;
                                let r = meter.alloc(len);
                                budget = meter.fuel;
                                r
                            } {
                                Err(e)
                            } else {
                                let mut s = String::with_capacity(len);
                                s.push_str(x);
                                s.push_str(y);
                                Ok(Value::Str(Rc::from(s)))
                            }
                        }
                        _ => Err(TYPE_FAULT.to_string()),
                    };
                    match joined {
                        Ok(v) => reg!(dst) = v,
                        Err(e) => fault!(e),
                    }
                }

                Instr::AddIntImm { dst, a, imm } => {
                    un!(dst, a, Int, |x| Value::Int(x.wrapping_add(i64::from(imm))));
                }
                Instr::LtIntImm { dst, a, imm } => {
                    un!(dst, a, Int, |x| Value::Bool(x < i64::from(imm)));
                }
                Instr::LeIntImm { dst, a, imm } => {
                    un!(dst, a, Int, |x| Value::Bool(x <= i64::from(imm)));
                }
                Instr::GtIntImm { dst, a, imm } => {
                    un!(dst, a, Int, |x| Value::Bool(x > i64::from(imm)));
                }
                Instr::GeIntImm { dst, a, imm } => {
                    un!(dst, a, Int, |x| Value::Bool(x >= i64::from(imm)));
                }
                Instr::EqIntImm { dst, a, imm } => {
                    un!(dst, a, Int, |x| Value::Bool(x == i64::from(imm)));
                }
                Instr::NeIntImm { dst, a, imm } => {
                    un!(dst, a, Int, |x| Value::Bool(x != i64::from(imm)));
                }
                Instr::AddFloatK { dst, a, k } => fk!(dst, a, k, |x, c| Value::Float(x + c)),
                Instr::SubFloatK { dst, a, k } => fk!(dst, a, k, |x, c| Value::Float(x - c)),
                Instr::MulFloatK { dst, a, k } => fk!(dst, a, k, |x, c| Value::Float(x * c)),
                Instr::DivFloatK { dst, a, k } => fk!(dst, a, k, |x, c| Value::Float(x / c)),
                Instr::LtFloatK { dst, a, k } => fk!(dst, a, k, |x, c| Value::Bool(x < c)),
                Instr::LeFloatK { dst, a, k } => fk!(dst, a, k, |x, c| Value::Bool(x <= c)),
                Instr::GtFloatK { dst, a, k } => fk!(dst, a, k, |x, c| Value::Bool(x > c)),
                Instr::GeFloatK { dst, a, k } => fk!(dst, a, k, |x, c| Value::Bool(x >= c)),

                Instr::GetComp { dst, src, comp } => {
                    let v = match (&reg!(src), comp) {
                        (Value::Vec2(v), c) => component2(*v, c),
                        (Value::Vec3(v), c) => component3(*v, c),
                        (Value::Quat(q), c) => component4(*q, c),
                        _ => None,
                    };
                    match v {
                        Some(x) => reg!(dst) = Value::Float(f64::from(x)),
                        None => fault!(TYPE_FAULT),
                    }
                }
                Instr::SetComp { dst, comp, src } => {
                    let x = match &reg!(src) {
                        Value::Float(x) => *x as f32,
                        _ => fault!(TYPE_FAULT),
                    };
                    let ok = match &mut reg!(dst) {
                        Value::Vec2(v) => set_component(v.as_mut(), comp, x),
                        Value::Vec3(v) => set_component(v.as_mut(), comp, x),
                        Value::Quat(q) => {
                            let mut arr = q.to_array();
                            let ok = set_component(&mut arr, comp, x);
                            *q = glam::Quat::from_array(arr);
                            ok
                        }
                        _ => false,
                    };
                    if !ok {
                        fault!(TYPE_FAULT);
                    }
                }

                Instr::NewArray { dst, start, count } => {
                    let s = base + start as usize;
                    metered!(meter.alloc(usize::from(count) * size_of::<Value>()));
                    let items = regs[s..s + count as usize].to_vec();
                    reg!(dst) = Value::array(items);
                }
                Instr::GetIndex { dst, arr, idx } => {
                    let r = match (&reg!(arr), &reg!(idx)) {
                        (Value::Array(items), Value::Int(i)) => match items.try_borrow() {
                            Ok(items) => {
                                match usize::try_from(*i).ok().and_then(|k| items.get(k)) {
                                    Some(v) => Ok(v.clone()),
                                    None => Err(format!(
                                        "index {i} out of bounds for array of length {}",
                                        items.len()
                                    )),
                                }
                            }
                            Err(_) => Err("array is currently borrowed by the host".to_string()),
                        },
                        _ => Err(TYPE_FAULT.to_string()),
                    };
                    match r {
                        Ok(v) => reg!(dst) = v,
                        Err(e) => fault!(e),
                    }
                }
                Instr::SetIndex { arr, idx, src } => {
                    let v = reg!(src).clone();
                    let r = match (&reg!(arr), &reg!(idx)) {
                        (Value::Array(items), Value::Int(i)) => match items.try_borrow_mut() {
                            Ok(mut items) => {
                                let len = items.len();
                                match usize::try_from(*i).ok().and_then(|k| items.get_mut(k)) {
                                    Some(slot) => {
                                        *slot = v;
                                        Ok(())
                                    }
                                    None => Err(format!(
                                        "index {i} out of bounds for array of length {len}"
                                    )),
                                }
                            }
                            Err(_) => Err("array is currently borrowed by the host".to_string()),
                        },
                        _ => Err(TYPE_FAULT.to_string()),
                    };
                    if let Err(e) = r {
                        fault!(e);
                    }
                    end_critical!();
                }

                Instr::Jump { target } => pc = target as usize,
                Instr::JumpIfFalse { cond, target } => match reg!(cond) {
                    Value::Bool(false) => pc = target as usize,
                    Value::Bool(true) => {}
                    _ => fault!(TYPE_FAULT),
                },
                Instr::JumpIfTrue { cond, target } => match reg!(cond) {
                    Value::Bool(true) => pc = target as usize,
                    Value::Bool(false) => {}
                    _ => fault!(TYPE_FAULT),
                },
                Instr::ForPrep { counter, target } => {
                    let c = base + counter as usize;
                    match (&regs[c], &regs[c + 1]) {
                        (Value::Int(x), Value::Int(end)) => {
                            if x >= end {
                                pc = target as usize;
                            }
                        }
                        _ => fault!(TYPE_FAULT),
                    }
                }
                Instr::ForLoop { counter, target } => {
                    let c = base + counter as usize;
                    let end = match &regs[c + 1] {
                        Value::Int(end) => *end,
                        _ => fault!(TYPE_FAULT),
                    };
                    match &mut regs[c] {
                        Value::Int(x) => {
                            *x = x.wrapping_add(1);
                            if *x < end {
                                pc = target as usize;
                            }
                        }
                        _ => fault!(TYPE_FAULT),
                    }
                }
                Instr::ForEach { base: b, target } => {
                    let s = base + b as usize;
                    let next = match (&regs[s], &regs[s + 1]) {
                        (Value::Array(items), Value::Int(i)) => match items.try_borrow() {
                            Ok(items) => {
                                Ok(usize::try_from(*i).ok().and_then(|k| items.get(k)).cloned())
                            }
                            Err(_) => Err("array is currently borrowed by the host".to_string()),
                        },
                        _ => Err(TYPE_FAULT.to_string()),
                    };
                    match next {
                        Ok(Some(v)) => {
                            regs[s + 2] = v;
                            if let Value::Int(i) = &mut regs[s + 1] {
                                *i += 1;
                            }
                        }
                        Ok(None) => pc = target as usize,
                        Err(e) => fault!(e),
                    }
                }

                Instr::Call {
                    func: callee_idx,
                    args,
                    dst,
                } => {
                    if frames.len() + 1 >= max_depth {
                        fault!(format!(
                            "stack overflow: maximum call depth of {max_depth} exceeded"
                        ));
                    }
                    let Some(callee) = module.functions.get(callee_idx as usize) else {
                        fault!("internal error: invalid function index");
                    };
                    let new_base = base + args as usize;
                    let needed = new_base + callee.num_regs as usize;
                    if needed > max_regs {
                        fault!("stack overflow: register stack exhausted");
                    }
                    if regs.len() < needed {
                        regs_vec.resize(needed, Value::Unit);
                        regs = regs_vec.as_mut_slice();
                    }
                    frames.push(Frame {
                        func: cur,
                        pc: pc as u32,
                        base: base as u32,
                        ret: (base + dst as usize) as u32,
                    });
                    cur = u32::from(callee_idx);
                    f = callee;
                    code = &callee.code;
                    base = new_base;
                    pc = 0;
                }
                Instr::CallHost { import, args, dst } => {
                    let Some(imp) = module.imports.get(import as usize) else {
                        fault!("internal error: invalid host import");
                    };
                    let start = base + args as usize;
                    let result = match regs.get(start..start + imp.argc) {
                        Some(argv) => (imp.func)(ctx, argv),
                        None => Err("internal error: argument window out of range".to_string()),
                    };
                    match result {
                        Ok(v) if v.shallow_matches(&imp.ret) => reg!(dst) = v,
                        Ok(v) => fault!(format!(
                            "host function `{}` returned a value of type `{}` but is declared to return `{}`",
                            imp.name,
                            v.kind_name(),
                            imp.ret
                        )),
                        Err(msg) => fault!(format!("host function `{}` failed: {msg}", imp.name)),
                    }
                }
                Instr::CallBuiltin { builtin, args, dst } => {
                    let start = base + args as usize;
                    let v = metered!(builtins::exec(
                        builtin,
                        regs.get(start..).unwrap_or(&[]),
                        rng,
                        meter
                    ));
                    reg!(dst) = v;
                }
                Instr::Print { args, count } => {
                    let start = base + args as usize;
                    let mut line = String::new();
                    let mut fits = true;
                    for (i, v) in regs[start..start + count as usize].iter().enumerate() {
                        if i > 0 {
                            line.push(' ');
                        }
                        if !v.write_bounded(&mut line, MAX_STRING_LEN) {
                            fits = false;
                            break;
                        }
                    }
                    if !fits {
                        fault!(format!(
                            "print output too large (the limit is {MAX_STRING_LEN} bytes per call)"
                        ));
                    }
                    metered!(meter.alloc(line.len()));
                    match print_handler {
                        Some(handler) => handler(&line),
                        None => output.push(line),
                    }
                }

                Instr::Take { dst, src } => {
                    let v = std::mem::take(&mut reg!(src));
                    reg!(dst) = v;
                }
                Instr::ClearGlobal { idx } => match globals.get_mut(idx as usize) {
                    Some(slot) => {
                        *slot = Value::Unit;
                        critical = true;
                    }
                    None => fault!("internal error: invalid global index"),
                },
                Instr::ClearIndex { arr, idx } => {
                    let r = match (&reg!(arr), &reg!(idx)) {
                        (Value::Array(items), Value::Int(i)) => match items.try_borrow_mut() {
                            Ok(mut items) => {
                                let len = items.len();
                                match usize::try_from(*i).ok().and_then(|k| items.get_mut(k)) {
                                    Some(slot) => {
                                        *slot = Value::Unit;
                                        critical = true;
                                        Ok(())
                                    }
                                    None => Err(format!(
                                        "index {i} out of bounds for array of length {len}"
                                    )),
                                }
                            }
                            Err(_) => Err("array is currently borrowed by the host".to_string()),
                        },
                        _ => Err(TYPE_FAULT.to_string()),
                    };
                    if let Err(e) = r {
                        fault!(e);
                    }
                }
                Instr::NewStruct { dst, start, ty } => {
                    let Some(st) = module.struct_types.get(ty as usize) else {
                        fault!("internal error: invalid struct type");
                    };
                    let n = st.fields.len();
                    let s = base + start as usize;
                    metered!(meter.alloc(n * size_of::<Value>()));
                    let Some(values) = regs.get(s..s + n) else {
                        fault!("internal error: field window out of range");
                    };
                    let fields: Box<[Value]> = values.into();
                    reg!(dst) = Value::Struct(Rc::new(StructValue {
                        ty: Rc::clone(st),
                        fields,
                    }));
                }
                Instr::GetField { dst, src, field } => {
                    let v = match &reg!(src) {
                        Value::Struct(s) => s.fields.get(field as usize).cloned(),
                        Value::Enum(e) => e.payload.get(field as usize).cloned(),
                        _ => None,
                    };
                    match v {
                        Some(v) => reg!(dst) = v,
                        None => fault!(TYPE_FAULT),
                    }
                }
                Instr::SetField { dst, field, src } => {
                    let v = reg!(src).clone();
                    if let Value::Struct(s) = &reg!(dst)
                        && Rc::strong_count(s) > 1
                    {
                        // Copy on write: the shared struct is cloned.
                        charge_cow!(s.fields.len());
                    }
                    let ok = match &mut reg!(dst) {
                        Value::Struct(s) => match Rc::make_mut(s).fields.get_mut(field as usize) {
                            Some(slot) => {
                                *slot = v;
                                true
                            }
                            None => false,
                        },
                        _ => false,
                    };
                    if !ok {
                        fault!(TYPE_FAULT);
                    }
                }
                Instr::ClearField { dst, field } => {
                    if let Value::Struct(s) = &reg!(dst)
                        && Rc::strong_count(s) > 1
                    {
                        charge_cow!(s.fields.len());
                    }
                    let ok = match &mut reg!(dst) {
                        Value::Struct(s) => match Rc::make_mut(s).fields.get_mut(field as usize) {
                            Some(slot) => {
                                *slot = Value::Unit;
                                true
                            }
                            None => false,
                        },
                        _ => false,
                    };
                    if !ok {
                        fault!(TYPE_FAULT);
                    }
                }
                Instr::NewVariant { dst, start, ctor } => {
                    let Some((ty, tag)) = module.variant_ctors.get(ctor as usize) else {
                        fault!("internal error: invalid enum constructor");
                    };
                    let n = ty.variants.get(*tag as usize).map_or(0, |v| v.fields.len());
                    let s = base + start as usize;
                    metered!(meter.alloc(n * size_of::<Value>()));
                    let Some(values) = regs.get(s..s + n) else {
                        fault!("internal error: payload window out of range");
                    };
                    reg!(dst) = ty.make(*tag, values.into());
                }
                Instr::GetTag { dst, src } => match &reg!(src) {
                    Value::Enum(e) => reg!(dst) = Value::Int(i64::from(e.tag)),
                    _ => fault!(TYPE_FAULT),
                },
                Instr::Switch { src, table } => {
                    let target = match &reg!(src) {
                        Value::Int(tag) => f
                            .jump_tables
                            .get(table as usize)
                            .and_then(|t| t.get(usize::try_from(*tag).ok()?))
                            .copied(),
                        _ => None,
                    };
                    match target {
                        Some(t) => pc = t as usize,
                        None => fault!("internal error: invalid match jump"),
                    }
                }
                Instr::NewMap { dst, start, count } => {
                    let s = base + start as usize;
                    let n = count as usize;
                    metered!(meter.alloc(n * 2 * size_of::<Value>()));
                    let Some(pairs) = regs.get(s..s + 2 * n) else {
                        fault!("internal error: map window out of range");
                    };
                    let mut map = BTreeMap::new();
                    for [k, v] in pairs.as_chunks::<2>().0 {
                        let Some(k) = MapKey::from_value(k) else {
                            fault!(TYPE_FAULT);
                        };
                        map.insert(k, v.clone());
                    }
                    reg!(dst) = Value::Map(Rc::new(std::cell::RefCell::new(map)));
                }
                Instr::GetMap { dst, map, key } => {
                    let r = match (&reg!(map), MapKey::from_value(&reg!(key))) {
                        (Value::Map(m), Some(k)) => match m.try_borrow() {
                            Ok(m) => m.get(&k).cloned().ok_or_else(|| builtins::missing_key(&k)),
                            Err(_) => Err("map is currently borrowed by the host".to_string()),
                        },
                        _ => Err(TYPE_FAULT.to_string()),
                    };
                    match r {
                        Ok(v) => reg!(dst) = v,
                        Err(e) => fault!(e),
                    }
                }
                Instr::SetMap { map, key, src } => {
                    let v = reg!(src).clone();
                    let (Value::Map(m), Some(k)) = (&reg!(map), MapKey::from_value(&reg!(key)))
                    else {
                        fault!(TYPE_FAULT);
                    };
                    let m = Rc::clone(m);
                    metered!(builtins::map_insert(&m, k, v, meter));
                    end_critical!();
                }
                Instr::ClearMapValue { map, key } => {
                    let r = match (&reg!(map), MapKey::from_value(&reg!(key))) {
                        (Value::Map(m), Some(k)) => match m.try_borrow_mut() {
                            Ok(mut m) => {
                                if let Some(slot) = m.get_mut(&k) {
                                    *slot = Value::Unit;
                                    critical = true;
                                }
                                Ok(())
                            }
                            Err(_) => Err("map is currently borrowed by the host".to_string()),
                        },
                        _ => Err(TYPE_FAULT.to_string()),
                    };
                    if let Err(e) = r {
                        fault!(e);
                    }
                }
                Instr::ForMap { base: b, target } => {
                    let s = base + b as usize;
                    let next = match &regs[s] {
                        Value::Map(m) => match m.try_borrow() {
                            Ok(m) => {
                                let entry = match &regs[s + 1] {
                                    Value::Bool(false) => m.iter().next(),
                                    cursor => match MapKey::from_value(cursor) {
                                        Some(k) => {
                                            m.range((Bound::Excluded(k), Bound::Unbounded)).next()
                                        }
                                        None => None,
                                    },
                                };
                                Ok(entry.map(|(k, v)| (k.to_value(), v.clone())))
                            }
                            Err(_) => Err("map is currently borrowed by the host".to_string()),
                        },
                        _ => Err(TYPE_FAULT.to_string()),
                    };
                    match next {
                        Ok(Some((k, v))) => {
                            regs[s + 1] = k.clone();
                            regs[s + 2] = k;
                            regs[s + 3] = v;
                        }
                        Ok(None) => pc = target as usize,
                        Err(e) => fault!(e),
                    }
                }
                Instr::ForPrepStep { counter, target } => {
                    let c = base + counter as usize;
                    match (&regs[c], &regs[c + 1], &regs[c + 2]) {
                        (_, _, Value::Int(0)) => {
                            fault!("the step of a `for` loop must not be zero")
                        }
                        (Value::Int(x), Value::Int(end), Value::Int(step)) => {
                            let empty = if *step > 0 { x >= end } else { x <= end };
                            if empty {
                                pc = target as usize;
                            }
                        }
                        _ => fault!(TYPE_FAULT),
                    }
                }
                Instr::ForLoopStep { counter, target } => {
                    let c = base + counter as usize;
                    let (end, step) = match (&regs[c + 1], &regs[c + 2]) {
                        (Value::Int(end), Value::Int(step)) => (*end, *step),
                        _ => fault!(TYPE_FAULT),
                    };
                    match &mut regs[c] {
                        Value::Int(x) => {
                            // Overflowing past the end of `int` ends the loop.
                            if let Some(next) = x.checked_add(step) {
                                *x = next;
                                let more = if step > 0 { next < end } else { next > end };
                                if more {
                                    pc = target as usize;
                                }
                            }
                        }
                        _ => fault!(TYPE_FAULT),
                    }
                }
                Instr::ConcatN { dst, start, count } => {
                    let s = base + start as usize;
                    let Some(parts) = regs.get(s..s + count as usize) else {
                        fault!("internal error: format window out of range");
                    };
                    let mut len = 0usize;
                    for p in parts {
                        match p {
                            Value::Str(x) => len = len.saturating_add(x.len()),
                            _ => fault!(TYPE_FAULT),
                        }
                    }
                    if len > MAX_STRING_LEN {
                        fault!(format!(
                            "string too large ({len} bytes; the limit is {MAX_STRING_LEN})"
                        ));
                    }
                    metered!(meter.alloc(len));
                    let mut out = String::with_capacity(len);
                    for p in parts {
                        if let Value::Str(x) = p {
                            out.push_str(x);
                        }
                    }
                    reg!(dst) = Value::Str(Rc::from(out));
                }
                Instr::Send { args } => {
                    let s = base + args as usize;
                    let target = match &regs[s] {
                        Value::Entity(e) => MessageTarget::Entity(*e),
                        _ => fault!(TYPE_FAULT),
                    };
                    let value = &regs[s + 1];
                    metered!(meter.send(value));
                    if outbox.len() >= MAX_PENDING_MESSAGES {
                        fault!(format!(
                            "message queue full ({MAX_PENDING_MESSAGES} messages are waiting to be delivered)"
                        ));
                    }
                    outbox.push(Message {
                        sender: self_entity,
                        target,
                        value: value.deep_clone(),
                    });
                }
                Instr::Broadcast { src } => {
                    let value = &reg!(src);
                    metered!(meter.send(value));
                    if outbox.len() >= MAX_PENDING_MESSAGES {
                        fault!(format!(
                            "message queue full ({MAX_PENDING_MESSAGES} messages are waiting to be delivered)"
                        ));
                    }
                    outbox.push(Message {
                        sender: self_entity,
                        target: MessageTarget::Broadcast,
                        value: value.deep_clone(),
                    });
                }

                Instr::CheckSame { a, b } => {
                    let same = match (&reg!(a), &reg!(b)) {
                        (Value::Struct(x), Value::Struct(y)) => Rc::ptr_eq(x, y),
                        (Value::Enum(x), Value::Enum(y)) => Rc::ptr_eq(x, y),
                        _ => false,
                    };
                    if !same {
                        fault!(
                            "the value holding the receiver of a `mut fn` call was changed while the method ran (the receiver is copied in and written back when the method returns), so the method's changes to `this` were not written back"
                        );
                    }
                }

                Instr::Return { src } => {
                    let v = std::mem::take(&mut reg!(src));
                    if let Some(caller) = finish_frame(regs, frames, f, base) {
                        let Some(cf) = module.functions.get(caller.func as usize) else {
                            fault!("internal error: invalid return frame");
                        };
                        regs[caller.ret as usize] = v;
                        cur = caller.func;
                        f = cf;
                        code = &cf.code;
                        base = caller.base as usize;
                        pc = caller.pc as usize;
                    } else {
                        meter.fuel = budget;
                        *last_instructions = meter.used();
                        return Ok(v);
                    }
                }
                Instr::ReturnUnit => {
                    if let Some(caller) = finish_frame(regs, frames, f, base) {
                        let Some(cf) = module.functions.get(caller.func as usize) else {
                            fault!("internal error: invalid return frame");
                        };
                        regs[caller.ret as usize] = Value::Unit;
                        cur = caller.func;
                        f = cf;
                        code = &cf.code;
                        base = caller.base as usize;
                        pc = caller.pc as usize;
                    } else {
                        meter.fuel = budget;
                        *last_instructions = meter.used();
                        return Ok(Value::Unit);
                    }
                }
            }
        }
    }
}

/// Builds the error for a fault and resets the VM stacks. Kept out of line
/// so that the interpreter loop stays compact.
#[cold]
#[inline(never)]
fn raise<C>(
    module: &Module<C>,
    regs: &mut Vec<Value>,
    frames: &mut Vec<Frame>,
    cur: u32,
    pc: usize,
    message: impl Into<String>,
) -> RuntimeError {
    let err = build_error(module, frames, cur, pc.saturating_sub(1), message.into());
    regs.clear();
    frames.clear();
    err
}

/// Clears the returning frame if needed and pops the caller frame.
fn finish_frame(
    regs: &mut [Value],
    frames: &mut Vec<Frame>,
    f: &Function,
    base: usize,
) -> Option<Frame> {
    if f.clear_on_return {
        // A `mut fn` method keeps register 0 (`this`): the caller writes it
        // back to the receiver.
        let start = base + usize::from(f.keep_receiver);
        let end = (base + f.num_regs as usize).min(regs.len());
        for r in &mut regs[start.min(end)..end] {
            *r = Value::Unit;
        }
    }
    frames.pop()
}

fn component2(v: glam::Vec2, c: u8) -> Option<f32> {
    match c {
        0 => Some(v.x),
        1 => Some(v.y),
        _ => None,
    }
}

fn component3(v: glam::Vec3, c: u8) -> Option<f32> {
    match c {
        0 => Some(v.x),
        1 => Some(v.y),
        2 => Some(v.z),
        _ => None,
    }
}

fn component4(q: glam::Quat, c: u8) -> Option<f32> {
    match c {
        0 => Some(q.x),
        1 => Some(q.y),
        2 => Some(q.z),
        3 => Some(q.w),
        _ => None,
    }
}

fn set_component(components: &mut [f32], comp: u8, x: f32) -> bool {
    match components.get_mut(comp as usize) {
        Some(slot) => {
            *slot = x;
            true
        }
        None => false,
    }
}

fn build_error<C>(
    module: &Module<C>,
    frames: &[Frame],
    cur: u32,
    pc: usize,
    message: String,
) -> RuntimeError {
    let location = |func: u32, pc: usize| -> (String, String, Option<Span>) {
        match module.functions.get(func as usize) {
            Some(f) => (
                f.name.to_string(),
                f.path.to_string(),
                f.spans.get(pc).copied(),
            ),
            None => ("<unknown>".to_string(), module.path.to_string(), None),
        }
    };
    let (name, path, span) = location(cur, pc);
    let mut trace = vec![TraceFrame {
        function: name,
        path: path.clone(),
        line: span.map_or(0, |s| s.line),
        col: span.map_or(0, |s| s.col),
    }];
    // Innermost first; the middle of a deep stack is replaced by a marker.
    let total = frames.len() + 1;
    let omit = total.saturating_sub(TRACE_INNER_FRAMES + TRACE_OUTER_FRAMES + 1);
    let omit = if omit > 0 { omit + 1 } else { 0 };
    for (i, frame) in frames.iter().rev().enumerate() {
        // Frame `i` here is trace entry `i + 1`.
        let entry = i + 1;
        if omit > 0 && (TRACE_INNER_FRAMES..TRACE_INNER_FRAMES + omit).contains(&entry) {
            if entry == TRACE_INNER_FRAMES {
                trace.push(TraceFrame {
                    function: format!("... {omit} frames omitted ..."),
                    path: String::new(),
                    line: 0,
                    col: 0,
                });
            }
            continue;
        }
        // The saved pc points after the call instruction.
        let (name, fpath, span) = location(frame.func, (frame.pc as usize).saturating_sub(1));
        trace.push(TraceFrame {
            function: name,
            path: fpath,
            line: span.map_or(0, |s| s.line),
            col: span.map_or(0, |s| s.col),
        });
    }
    RuntimeError {
        message,
        path,
        span,
        trace,
    }
}
#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_config() {
        let c = VmConfig::default();
        assert_eq!(c.instruction_budget, Some(10_000_000));
        assert_eq!(c.max_call_depth, 1024);
        assert_eq!(c.max_registers, 1 << 20);
        let mut vm = Vm::new();
        vm.config_mut().max_call_depth = 5;
        assert_eq!(vm.config().max_call_depth, 5);
        assert!(format!("{vm:?}").contains("Vm"));
        assert_eq!(vm.last_instruction_count(), 0);
        assert!(vm.take_output().is_empty());
    }

    #[test]
    fn runtime_error_formatting_without_location() {
        let e = RuntimeError::new("bad args", "a.spark");
        assert_eq!((e.line(), e.col()), (0, 0));
        assert_eq!(e.to_string(), "runtime error: bad args in a.spark");
        assert_eq!(e.render("source"), "runtime error: bad args\n");
    }

    #[test]
    fn runtime_error_formatting_with_location() {
        let e = RuntimeError {
            message: "boom".into(),
            path: "p.spark".into(),
            span: Some(Span::new(0, 3, 1, 1)),
            trace: vec![TraceFrame {
                function: "main".into(),
                path: "p.spark".into(),
                line: 1,
                col: 1,
            }],
        };
        assert_eq!(
            e.to_string(),
            "runtime error: boom at p.spark:1:1\n    at main (p.spark:1:1)"
        );
        let r = e.render("abc");
        assert!(
            r.starts_with("runtime error: boom\n --> p.spark:1:1\n"),
            "{r}"
        );
        assert!(r.contains("1 | abc\n  | ^^^\n"), "{r}");
        assert!(r.ends_with("    at main (p.spark:1:1)\n"), "{r}");
    }

    #[test]
    fn component_helpers() {
        assert_eq!(component2(glam::Vec2::new(1.0, 2.0), 1), Some(2.0));
        assert_eq!(component2(glam::Vec2::ONE, 2), None);
        assert_eq!(component3(glam::Vec3::Z, 2), Some(1.0));
        assert_eq!(component3(glam::Vec3::Z, 3), None);
        assert_eq!(component4(glam::Quat::IDENTITY, 3), Some(1.0));
        assert_eq!(component4(glam::Quat::IDENTITY, 4), None);
        let mut a = [0.0f32; 2];
        assert!(set_component(&mut a, 1, 5.0));
        assert!(!set_component(&mut a, 2, 5.0));
        assert_eq!(a, [0.0, 5.0]);
    }
}
