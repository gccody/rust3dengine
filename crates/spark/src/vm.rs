//! The register virtual machine.
//!
//! A [`Vm`] owns one contiguous register stack and a call-frame stack that
//! are reused across calls, so steady-state execution performs no heap
//! allocation for calls. Script-to-script calls never recurse on the Rust
//! stack: the interpreter loop switches frames in place, which makes deep
//! script recursion a clean [`RuntimeError`] instead of a native stack
//! overflow.

mod fast;
mod profile;

use profile::CallProfile;
pub use profile::{CallRecord, MAX_RECORDS as MAX_CALL_RECORDS};

use crate::builtins::{self, Builtin, MAX_STRING_LEN, TYPE_FAULT};
use crate::bytecode::{CoOp, Function, HostImport, Instr, Module, Reg, WaitKind};
use crate::coroutine::{CoTable, Saved, Wait};
use crate::debug::{
    CallOutcome, Debugger, PauseReason, Resume, StackFrame, Step, Variable, line_pause,
    return_pause, step_pause,
};
use crate::diagnostic::render_snippet;
use crate::map::KeyRef;
use crate::meter::Meter;
use crate::rng::{DEFAULT_SEED, Rng};
use crate::span::Span;
use crate::value::{Array, EnumValue, MapKey, PackedQuat, StructValue, Value};
use std::collections::VecDeque;
use std::fmt;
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
    /// The `send` call that queued it (`None` for broadcasts): a message
    /// that reaches no one because its target is not set or was destroyed
    /// is reported at this place.
    pub site: Option<SendSite>,
    /// The sending code's call stack, innermost first, recorded only
    /// while a debugger is armed (empty otherwise): a debugger stopped in
    /// the handler shows where the message came from.
    pub trace: Vec<TraceFrame>,
}

/// Where a `target.send(value)` call is in the source.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct SendSite {
    /// Script path of the function that sent it.
    pub path: Rc<str>,
    /// 1-based line.
    pub line: u32,
    /// 1-based column.
    pub col: u32,
}

/// The warning for a `send` whose target is not set (see
/// [`PauseReason::Warning`]): the message reaches no one.
pub const UNSET_TARGET_WARNING: &str = "`send` to an entity that is not set: the message reaches no one (an `export var` with no entity assigned in the inspector, a variable that was never assigned, or a `world.find` that found nothing)";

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
    /// Whether hot functions are compiled to machine code (see
    /// [`JitMode`]). Defaults to [`JitMode::from_env`]. Results, errors,
    /// instruction counts and allocation charges are the same in every
    /// mode; only speed differs.
    pub jit: JitMode,
}

/// The native-code tier of the VM (`docs/spark/jit.md`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum JitMode {
    /// Interpret everything.
    Off,
    /// Compile functions once they are hot (the default).
    #[default]
    Auto,
    /// Compile every function on its first call and enter loops at their
    /// first back-edge (for testing the JIT).
    Eager,
}

impl JitMode {
    /// The mode selected by the `SPARK_JIT` environment variable: `0` or
    /// `off` for [`JitMode::Off`], `force` or `eager` for
    /// [`JitMode::Eager`], anything else (or unset) for [`JitMode::Auto`].
    /// Builds without the `jit` feature, or on CPUs it does not support,
    /// always interpret.
    #[must_use]
    pub fn from_env() -> Self {
        static MODE: std::sync::OnceLock<JitMode> = std::sync::OnceLock::new();
        *MODE.get_or_init(|| match std::env::var("SPARK_JIT").as_deref() {
            Ok("0" | "off" | "false") => JitMode::Off,
            Ok("force" | "eager") => JitMode::Eager,
            _ => JitMode::Auto,
        })
    }

    /// `true` if this build contains the native-code tier.
    #[must_use]
    pub fn available() -> bool {
        crate::jit::ENABLED
    }

    /// `true` if this build's JIT reads and writes arrays and structs in
    /// machine code. That needs the container layout probe to have matched
    /// this toolchain (see `docs/spark/jit.md`) and is switched off by
    /// `SPARK_JIT_INLINE=0`; otherwise every container access goes through
    /// a helper.
    #[must_use]
    pub fn inline_containers() -> bool {
        crate::jit::inline_containers()
    }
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
            jit: JitMode::from_env(),
        }
    }
}

/// Maximum number of bytes of `print` output a [`Vm`] buffers while no print
/// handler is installed. When exceeded, the oldest lines are dropped (and
/// [`Vm::take_output`] reports how many).
pub const MAX_BUFFERED_OUTPUT: usize = 4 << 20;

/// Bounded buffer of `print` lines.
#[derive(Debug, Default)]
pub(crate) struct OutputBuffer {
    lines: VecDeque<String>,
    bytes: usize,
    dropped: u64,
}

impl OutputBuffer {
    pub(crate) fn push(&mut self, mut line: String) {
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
pub(crate) struct Frame {
    pub(crate) func: u32,
    pub(crate) pc: u32,
    pub(crate) base: u32,
    /// Caller register (relative to `base`) that receives the result.
    pub(crate) ret: Reg,
}

/// Fault of `CheckSame`: a `mut fn` receiver was replaced during the call.
pub(crate) const CHECK_SAME_FAULT: &str = "the value holding the receiver of a `mut fn` call was changed while the method ran (the receiver is copied in and written back when the method returns), so the method's changes to `this` were not written back";

/// Registers addressable by one frame: every `u16` register operand.
pub(crate) const WINDOW: usize = 1 << 16;

/// The register window of the frame starting at `base`, growing the stack
/// so that it holds `WINDOW` registers from there. Because the window is a
/// fixed-size array and register operands are `u16`, the interpreter's
/// register accesses are statically in bounds: no per-access check, and no
/// `unsafe`. The cost is a constant `WINDOW` slots (1.5 MB) of slack above
/// the deepest frame. The logical limits (`max_registers`, each function's
/// register count) are still checked on every call. `None` only if `base`
/// is beyond any possible stack (an internal error).
#[inline(always)]
fn window(regs: &mut Vec<Value>, base: usize) -> Option<&mut [Value; WINDOW]> {
    if regs.len().saturating_sub(base) < WINDOW {
        grow_window(regs, base)?;
    }
    regs.get_mut(base..)?.first_chunk_mut()
}

/// Grows the register stack for [`window`] (once per new maximum depth).
#[cold]
#[inline(never)]
fn grow_window(regs: &mut Vec<Value>, base: usize) -> Option<()> {
    regs.resize(base.checked_add(WINDOW)?, Value::Unit);
    Some(())
}

/// Interpreter position: where a call (re)starts.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Pos {
    /// Current function.
    pub(crate) cur: u32,
    /// Next instruction.
    pub(crate) pc: usize,
    /// Register base of the current frame.
    pub(crate) base: usize,
    /// Inside a write-back sequence (see `critical` in the interpreter).
    critical: bool,
    /// Source line the debugger last saw in the current frame (0: none).
    line: u32,
}

/// How the interpreter loop ended.
pub(crate) enum Exit {
    /// The top-level function returned.
    Done(Value),
    /// A debuggable call paused (its state is parked in the VM).
    Pause(Box<PausePoint>),
    /// A nested run (see [`call_nested`]) faulted; the stacks are left as
    /// they were at the fault. (Read only by the native-code tier.)
    #[cfg_attr(not(spark_jit), allow(dead_code))]
    Fault(Box<NestedFault>),
    /// The running coroutine waits (its frames stay on the stacks).
    Yield(Box<YieldPoint>),
}

/// Where a coroutine suspended (see [`Exit::Yield`]).
pub(crate) struct YieldPoint {
    pos: Pos,
    wait: Wait,
}

/// How a coroutine run begins.
pub(crate) enum CoStart {
    /// Its first run: the function and its arguments.
    New { func: u32, args: Vec<Value> },
    /// After a wait.
    Resume(Box<Saved>),
}

/// How a coroutine run ended.
pub(crate) enum CoRun {
    /// The coroutine's function returned.
    Finished,
    /// It waits again.
    Waiting(Wait, Box<Saved>),
    /// It paused in the debugger (continue it with `resume_paused_with`).
    Paused,
}

/// Where a nested run faulted (see [`Exit::Fault`]).
#[cfg_attr(not(spark_jit), allow(dead_code))]
pub(crate) struct NestedFault {
    cur: u32,
    pc: usize,
    base: usize,
    message: String,
}

/// Interpreter state at a pause (registers and frames stay in the VM).
pub(crate) struct PausePoint {
    pos: Pos,
    deferred: Option<String>,
    /// Instruction the innermost frame is at (for display).
    at: usize,
    reason: PauseReason,
    /// Paused waiting for a script-handle call that paused on another VM
    /// (see [`crate::PAUSED_IN_CALL`]): the register its result goes to.
    awaiting: Option<usize>,
}

/// A debuggable call that paused, with everything needed to continue it.
struct Suspended {
    /// [`Instance`](crate::Instance) the call belongs to.
    instance: u64,
    regs: Vec<Value>,
    frames: Vec<Frame>,
    pos: Pos,
    deferred: Option<String>,
    at: usize,
    meter: Meter,
    reason: PauseReason,
    /// The step that was pending when the call paused (for
    /// [`Resume::Skip`]).
    step: Option<Step>,
    /// The paused call is a coroutine run (it may wait when continued).
    coroutine: bool,
    /// Waiting for a script-handle call: the register of its result.
    awaiting: Option<usize>,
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
    debugger: Option<Box<Debugger>>,
    suspended: Option<Box<Suspended>>,
    /// A run on behalf of machine code ([`call_nested`]): a fault returns
    /// [`Exit::Fault`] and leaves the register and frame stacks intact
    /// (machine code further out still uses them).
    nested: bool,
    /// Frames below this run's first one that count towards
    /// `max_call_depth` (native and interpreter frames of a nested run's
    /// callers; 0 for top-level calls).
    depth_base: usize,
    /// Per-function call timing, while on (see [`Vm::set_call_profiling`]).
    profile: Option<Box<CallProfile>>,
    /// The coroutines of the instance whose call is running (lent by the
    /// instance for the call, see [`crate::coroutine`]).
    pub(crate) co: CoTable,
    /// The running top-level call is a coroutine run: `wait` suspends it.
    in_coroutine: bool,
    /// The running call is debuggable (it can pause, so a script-handle
    /// call may pause inside the called function, see
    /// [`crate::ScriptCall::debugger`]).
    pausable: bool,
    /// A paused coroutine run that waited when the debugger continued it
    /// (taken by the instance, see [`Vm::take_yielded`]).
    yielded: Option<(Wait, Box<Saved>)>,
    /// The host's frame number (see [`Vm::begin_frame`]).
    frame: u64,
}

impl fmt::Debug for Vm {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Vm")
            .field("config", &self.config)
            .field("registers", &self.regs.len())
            .field("has_print_handler", &self.print_handler.is_some())
            .field("buffered_output", &self.output.lines.len())
            .field("pending_messages", &self.outbox.len())
            .field("debugger", &self.debugger)
            .field("paused", &self.suspended.is_some())
            .field("call_profiling", &self.profile.is_some())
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
            debugger: None,
            suspended: None,
            nested: false,
            depth_base: 0,
            profile: None,
            co: CoTable::default(),
            in_coroutine: false,
            pausable: false,
            yielded: None,
            frame: 0,
        }
    }

    /// Tells the VM a new frame began. Hosts that run coroutine passes
    /// (see [`crate::coroutine`]) call it once per frame, before any hook
    /// of the frame runs, so a wait that begins in a hook before the
    /// frame's pass does not count that frame's time: `wait(0.5)` in
    /// `on_update` waits 0.5 s from that frame on, not from the previous
    /// one. Without it, a wait skips the first pass after it began.
    pub fn begin_frame(&mut self) {
        self.frame = self.frame.wrapping_add(1);
    }

    /// The frame number counted by [`Vm::begin_frame`].
    #[must_use]
    pub fn frame(&self) -> u64 {
        self.frame
    }

    /// Switches per-function call timing on or off (see [`CallRecord`]).
    /// While on, calls run in the interpreter copy that records every
    /// function entry and exit, without the fast loop and the native-code
    /// tier: profiled scripts run slower, and the times compare functions
    /// with each other. Switching off drops records not yet taken.
    pub fn set_call_profiling(&mut self, on: bool) {
        match (on, self.profile.is_some()) {
            (true, false) => self.profile = Some(Box::default()),
            (false, true) => self.profile = None,
            _ => {}
        }
    }

    /// Is per-function call timing on?
    #[must_use]
    pub fn is_call_profiling(&self) -> bool {
        self.profile.is_some()
    }

    /// The calls that finished since the last take, callees before their
    /// callers (empty while call timing is off). Calls still running are
    /// closed now; take after each top-level call.
    pub fn take_call_records(&mut self) -> Vec<CallRecord> {
        self.profile
            .as_deref_mut()
            .map(CallProfile::take_records)
            .unwrap_or_default()
    }

    /// Calls not recorded because more than [`MAX_CALL_RECORDS`] finished
    /// between two takes.
    #[must_use]
    pub fn dropped_call_records(&self) -> u64 {
        self.profile.as_deref().map_or(0, CallProfile::dropped)
    }

    /// Attaches (or with `None` detaches) a [`Debugger`]. Only calls made
    /// with the debuggable `Instance` methods
    /// ([`Instance::call_hook_debuggable`](crate::Instance::call_hook_debuggable),
    /// [`Instance::deliver_message_debuggable`](crate::Instance::deliver_message_debuggable))
    /// can pause. Detaching does not abandon a call that is already paused.
    pub fn set_debugger(&mut self, debugger: Option<Debugger>) {
        self.debugger = debugger.map(Box::new);
    }

    /// The attached debugger.
    #[must_use]
    pub fn debugger(&self) -> Option<&Debugger> {
        self.debugger.as_deref()
    }

    /// Mutable access to the attached debugger (to change breakpoints).
    pub fn debugger_mut(&mut self) -> Option<&mut Debugger> {
        self.debugger.as_deref_mut()
    }

    /// Is a debuggable call paused?
    #[must_use]
    pub fn is_paused(&self) -> bool {
        self.suspended.is_some()
    }

    /// Why the paused call paused.
    #[must_use]
    pub fn pause_reason(&self) -> Option<&PauseReason> {
        self.suspended.as_ref().map(|s| &s.reason)
    }

    /// Discards the paused call without running the rest of it (e.g. when
    /// the host stops the game). The instance keeps the global values it
    /// had at the pause. Returns `true` if a call was paused.
    pub fn abandon_paused(&mut self) -> bool {
        self.suspended.take().is_some()
    }

    /// Is `instance` the owner of the paused call?
    pub(crate) fn is_paused_on(&self, instance: u64) -> bool {
        self.suspended
            .as_ref()
            .is_some_and(|s| s.instance == instance)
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

    /// Reserved capacity of the register stack (for the JIT's tests).
    #[cfg(all(test, spark_jit))]
    pub(crate) fn regs_capacity(&self) -> usize {
        self.regs.capacity()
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
    /// `meter`, so several calls can share one budget. Never pauses.
    #[allow(clippy::too_many_arguments)]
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
        let pos = self.enter(module, func, args)?;
        let in_coroutine = std::mem::replace(&mut self.in_coroutine, false);
        // This call never pauses, so neither do the functions it calls.
        let pausable = std::mem::replace(&mut self.pausable, false);
        let exit = if self.profile.is_some() {
            // The recording copy, watching no lines: this call never pauses.
            self.interpret::<C, true>(
                module,
                globals,
                self_entity,
                ctx,
                meter,
                pos,
                None,
                false,
                false,
            )
        } else {
            self.interpret::<C, false>(
                module,
                globals,
                self_entity,
                ctx,
                meter,
                pos,
                None,
                false,
                false,
            )
        };
        self.in_coroutine = in_coroutine;
        self.pausable = pausable;
        match exit? {
            Exit::Done(v) => Ok(v),
            Exit::Pause(_) | Exit::Fault(_) | Exit::Yield(_) => {
                Err(self.internal_pause_error(module))
            }
        }
    }

    /// Runs function `func` as a call that may pause in the debugger on
    /// behalf of instance `instance` (see [`crate::debug`]). A call made
    /// while another call is paused never pauses.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn execute_debuggable<C>(
        &mut self,
        module: &Module<C>,
        globals: &mut [Value],
        self_entity: u64,
        func: u32,
        args: &[Value],
        ctx: &mut C,
        instance: u64,
    ) -> Result<CallOutcome<Value>, RuntimeError> {
        let mut meter = self.new_meter();
        if self.suspended.is_some() {
            return self
                .execute_metered(module, globals, self_entity, func, args, ctx, &mut meter)
                .map(CallOutcome::Done);
        }
        let pos = self.enter(module, func, args)?;
        self.run_debuggable(
            module,
            globals,
            self_entity,
            ctx,
            meter,
            pos,
            None,
            instance,
        )
    }

    /// Is the paused call waiting for a function it called through a
    /// script handle (see [`crate::PAUSED_IN_CALL`])?
    #[must_use]
    pub fn is_awaiting_call(&self) -> bool {
        self.suspended
            .as_ref()
            .is_some_and(|s| s.awaiting.is_some())
    }

    /// Continues the paused call of `instance` (see [`Resume`]); `result` is the result of
    /// the script-handle call it waits for (`None` if it waits for none).
    /// A call that waited goes on after the handle call: with `how` a
    /// step (the called function was stepped out of, or past its end), it
    /// pauses again right away at the call site, on the calling line; with
    /// [`Resume::Skip`] it keeps the step it had when it called; an `Err`
    /// fails it at the call.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn resume_paused_with<C>(
        &mut self,
        module: &Module<C>,
        globals: &mut [Value],
        self_entity: u64,
        ctx: &mut C,
        instance: u64,
        how: Resume,
        result: Option<Result<Value, String>>,
    ) -> Result<CallOutcome<Value>, RuntimeError> {
        let Some(susp) = self.suspended.take_if(|s| s.instance == instance) else {
            return Err(RuntimeError::new(
                "this instance has no paused call to resume",
                &module.path,
            ));
        };
        if susp.awaiting.is_some() != result.is_some() {
            let msg = if susp.awaiting.is_some() {
                "the paused call waits for the result of a function it called through a script handle"
            } else {
                "the paused call does not wait for a script-handle call"
            };
            self.suspended = Some(susp);
            return Err(RuntimeError::new(msg, &module.path));
        }
        let Suspended {
            mut regs,
            frames,
            pos,
            deferred,
            meter,
            reason,
            step: pending,
            instance: _,
            at,
            coroutine,
            awaiting,
        } = *susp;
        // Steps count call depth from the paused frame.
        let depth = frames.len();
        if let (Some(slot), Some(result)) = (awaiting, result) {
            match result {
                Ok(v) => {
                    if let Some(r) = regs.get_mut(slot) {
                        put(r, v);
                    }
                }
                Err(message) => {
                    if let Some(d) = self.debugger.as_deref_mut() {
                        d.step = None;
                    }
                    self.regs.clear();
                    self.frames.clear();
                    self.last_instructions = meter.used();
                    return Err(build_error(module, &frames, pos.cur, at, message));
                }
            }
            // A step that left the called function (Step Out, or a step
            // past its end) stops at the call site, right after the call,
            // like Rider's and Visual Studio's: the caller is still on the
            // calling line, not on whatever line runs next.
            if matches!(how, Resume::StepInto | Resume::StepOver | Resume::StepOut) {
                if let Some(d) = self.debugger.as_deref_mut() {
                    d.step = None;
                }
                self.suspended = Some(Box::new(Suspended {
                    instance,
                    regs,
                    frames,
                    pos,
                    deferred,
                    at,
                    meter,
                    reason: PauseReason::Step,
                    step: None,
                    coroutine,
                    awaiting: None,
                }));
                return Ok(CallOutcome::Paused);
            }
            let step = match how {
                Resume::Skip => pending,
                _ => None,
            };
            if step.is_some() || self.debugger.is_some() {
                self.debugger.get_or_insert_with(Box::default).step = step;
            }
            self.regs = regs;
            self.frames = frames;
            self.in_coroutine = coroutine;
            let r = self.run_debuggable(
                module,
                globals,
                self_entity,
                ctx,
                meter,
                pos,
                deferred,
                instance,
            );
            if self.suspended.is_none() {
                self.in_coroutine = false;
            }
            return r;
        }
        let step = match how {
            Resume::Continue => None,
            Resume::StepInto => Some(Step::Any),
            Resume::StepOver => Some(Step::Over(depth)),
            Resume::StepOut => Some(Step::Out(depth)),
            Resume::Skip if reason == PauseReason::Breakpoint => {
                if let Some(again) = step_pause(pending, depth) {
                    // The step would have stopped on this line anyway.
                    self.suspended = Some(Box::new(Suspended {
                        instance,
                        regs,
                        frames,
                        pos,
                        deferred,
                        at,
                        meter,
                        reason: again,
                        step: None,
                        coroutine,
                        awaiting: None,
                    }));
                    return Ok(CallOutcome::Paused);
                }
                pending
            }
            Resume::Skip => None,
        };
        if let PauseReason::Error(e) = reason {
            // A fault cannot be continued: the call fails now, and no step
            // is left behind to stop some unrelated later call.
            if let Some(d) = self.debugger.as_deref_mut() {
                d.step = None;
            }
            self.regs.clear();
            self.frames.clear();
            self.last_instructions = meter.used();
            return Err(e);
        }
        if step.is_some() || self.debugger.is_some() {
            self.debugger.get_or_insert_with(Box::default).step = step;
        }
        self.regs = regs;
        self.frames = frames;
        self.in_coroutine = coroutine;
        let r = self.run_debuggable(
            module,
            globals,
            self_entity,
            ctx,
            meter,
            pos,
            deferred,
            instance,
        );
        if !self.suspended.is_some() {
            self.in_coroutine = false;
        }
        r
    }

    /// Runs the interpreter for a debuggable call and parks its state if it
    /// pauses.
    #[allow(clippy::too_many_arguments)]
    fn run_debuggable<C>(
        &mut self,
        module: &Module<C>,
        globals: &mut [Value],
        self_entity: u64,
        ctx: &mut C,
        mut meter: Meter,
        pos: Pos,
        deferred: Option<String>,
        instance: u64,
    ) -> Result<CallOutcome<Value>, RuntimeError> {
        let pause_on_error = self.debugger.as_ref().is_some_and(|d| d.pause_on_error());
        // Only calls that can reach a breakpoint (or a pending step) pay
        // for line checks; faults pause on the normal path too.
        let armed = self
            .debugger
            .as_ref()
            .is_some_and(|d| d.arms(&module.source_paths));
        let pausable = std::mem::replace(&mut self.pausable, true);
        let exit = if armed || self.profile.is_some() {
            self.interpret::<C, true>(
                module,
                globals,
                self_entity,
                ctx,
                &mut meter,
                pos,
                deferred,
                pause_on_error,
                armed,
            )
        } else {
            self.interpret::<C, false>(
                module,
                globals,
                self_entity,
                ctx,
                &mut meter,
                pos,
                deferred,
                pause_on_error,
                false,
            )
        };
        self.pausable = pausable;
        match exit {
            Ok(Exit::Pause(point)) => {
                let PausePoint {
                    pos,
                    deferred,
                    at,
                    reason,
                    awaiting,
                } = *point;
                // Whatever stopped the call, a pending step is used up
                // (kept with the call for `Resume::Skip`).
                let step = self.debugger.as_deref_mut().and_then(|d| d.step.take());
                self.suspended = Some(Box::new(Suspended {
                    instance,
                    regs: std::mem::take(&mut self.regs),
                    frames: std::mem::take(&mut self.frames),
                    pos,
                    deferred,
                    at,
                    meter,
                    reason,
                    step,
                    coroutine: self.in_coroutine,
                    awaiting,
                }));
                Ok(CallOutcome::Paused)
            }
            Ok(Exit::Yield(point)) => {
                // Only a coroutine run yields: its state goes to the
                // instance (`take_yielded`); the call itself is done.
                if let Some(d) = self.debugger.as_deref_mut() {
                    d.call_finished();
                }
                let saved = self.save_yield(module, point.pos);
                self.yielded = Some((point.wait, saved));
                Ok(CallOutcome::Done(Value::Unit))
            }
            other => {
                if let Some(d) = self.debugger.as_deref_mut() {
                    d.call_finished();
                }
                other.map(|e| match e {
                    Exit::Done(v) => CallOutcome::Done(v),
                    Exit::Pause(_) | Exit::Fault(_) | Exit::Yield(_) => CallOutcome::Paused,
                })
            }
        }
    }

    /// Runs a coroutine (its first run or after a wait) until it waits,
    /// returns, faults or — with `debug` set to the instance and no other
    /// call paused — pauses in the debugger. Every run is a top-level call
    /// with its own instruction and allocation budget.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn run_coroutine<C>(
        &mut self,
        module: &Module<C>,
        globals: &mut [Value],
        self_entity: u64,
        ctx: &mut C,
        start: CoStart,
        debug: Option<u64>,
    ) -> Result<CoRun, RuntimeError> {
        let pos = match start {
            CoStart::New { func, args } => self.enter(module, func, &args)?,
            CoStart::Resume(saved) => self.restore(module, *saved),
        };
        self.in_coroutine = true;
        let r = match debug {
            Some(instance) if self.suspended.is_none() => {
                let meter = self.new_meter();
                self.yielded = None;
                match self.run_debuggable(
                    module,
                    globals,
                    self_entity,
                    ctx,
                    meter,
                    pos,
                    None,
                    instance,
                ) {
                    Ok(CallOutcome::Paused) => Ok(CoRun::Paused),
                    Ok(CallOutcome::Done(_)) => Ok(match self.yielded.take() {
                        Some((wait, saved)) => CoRun::Waiting(wait, saved),
                        None => CoRun::Finished,
                    }),
                    Err(e) => Err(e),
                }
            }
            _ => {
                let mut meter = self.new_meter();
                let exit = if self.profile.is_some() {
                    self.interpret::<C, true>(
                        module,
                        globals,
                        self_entity,
                        ctx,
                        &mut meter,
                        pos,
                        None,
                        false,
                        false,
                    )
                } else {
                    self.interpret::<C, false>(
                        module,
                        globals,
                        self_entity,
                        ctx,
                        &mut meter,
                        pos,
                        None,
                        false,
                        false,
                    )
                };
                match exit {
                    Ok(Exit::Done(_)) => Ok(CoRun::Finished),
                    Ok(Exit::Yield(point)) => {
                        let saved = self.save_yield(module, point.pos);
                        Ok(CoRun::Waiting(point.wait, saved))
                    }
                    Ok(Exit::Pause(_) | Exit::Fault(_)) => Err(self.internal_pause_error(module)),
                    Err(e) => Err(e),
                }
            }
        };
        if !matches!(r, Ok(CoRun::Paused)) {
            self.in_coroutine = false;
        }
        r
    }

    /// A paused coroutine run that waited when the debugger continued it:
    /// what it waits for and its state (see [`Vm::run_coroutine`]).
    pub(crate) fn take_yielded(&mut self) -> Option<(Wait, Box<Saved>)> {
        self.yielded.take()
    }

    /// Is the paused call a coroutine run?
    pub(crate) fn paused_coroutine(&self) -> bool {
        self.suspended.as_ref().is_some_and(|s| s.coroutine)
    }

    /// Moves the frames and registers of a coroutine that waits at `pos`
    /// out of the VM.
    fn save_yield<C>(&mut self, module: &Module<C>, pos: Pos) -> Box<Saved> {
        let top = module
            .functions
            .get(pos.cur as usize)
            .map_or(0, |f| pos.base + f.num_regs as usize)
            .min(self.regs.len());
        let regs = self.regs[..top].iter_mut().map(std::mem::take).collect();
        let frames = std::mem::take(&mut self.frames);
        Box::new(Saved { regs, frames, pos })
    }

    /// Puts a suspended coroutine's frames and registers back on the
    /// stacks; where it continues.
    fn restore<C>(&mut self, module: &Module<C>, saved: Saved) -> Pos {
        let Saved { regs, frames, pos } = saved;
        self.frames.clear();
        self.frames.extend(frames);
        if self.regs.len() < regs.len() {
            self.regs.resize(regs.len(), Value::Unit);
        }
        for (slot, v) in self.regs.iter_mut().zip(regs) {
            *slot = v;
        }
        if let Some(p) = self.profile.as_deref_mut() {
            p.begin();
            for fi in self.frames.iter().map(|fr| fr.func).chain([pos.cur]) {
                if let Some(f) = module.functions.get(fi as usize) {
                    p.enter(&f.name, &f.path);
                }
            }
        }
        pos
    }

    #[cold]
    fn internal_pause_error<C>(&mut self, module: &Module<C>) -> RuntimeError {
        self.regs.clear();
        self.frames.clear();
        RuntimeError::new("internal error: a non-debuggable call paused", &module.path)
    }

    /// Prepares the stacks for a new top-level call of `func`.
    fn enter<C>(
        &mut self,
        module: &Module<C>,
        func: u32,
        args: &[Value],
    ) -> Result<Pos, RuntimeError> {
        self.frames.clear();
        let max_regs = self.config.max_registers.min(u32::MAX as usize);
        let Some(f) = module.functions.get(func as usize) else {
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
        if self.regs.len() < f.num_regs as usize {
            self.regs.resize(f.num_regs as usize, Value::Unit);
        }
        for (slot, a) in self.regs.iter_mut().zip(args) {
            slot.clone_from(a);
        }
        if let Some(p) = self.profile.as_deref_mut() {
            p.begin();
            p.enter(&f.name, &f.path);
        }
        Ok(Pos {
            cur: func,
            pc: 0,
            base: 0,
            critical: false,
            line: 0,
        })
    }

    /// The paused call's stack, innermost frame first (empty when nothing
    /// is paused). `module` must be the paused instance's module.
    pub(crate) fn paused_stack<C>(&self, module: &Module<C>) -> Vec<StackFrame> {
        let Some(s) = &self.suspended else {
            return Vec::new();
        };
        let frame = |func: u32, pc: usize| match module.functions.get(func as usize) {
            Some(f) => {
                let span = f.spans.get(pc).copied();
                StackFrame {
                    function: f.name.to_string(),
                    path: f.path.to_string(),
                    line: span.map_or(0, |s| s.line),
                    col: span.map_or(0, |s| s.col),
                }
            }
            None => StackFrame {
                function: "<unknown>".to_string(),
                path: module.path.to_string(),
                line: 0,
                col: 0,
            },
        };
        let mut out = Vec::with_capacity(s.frames.len() + 1);
        out.push(frame(s.pos.cur, s.at));
        for fr in s.frames.iter().rev() {
            // The saved pc points after the call instruction.
            out.push(frame(fr.func, (fr.pc as usize).saturating_sub(1)));
        }
        out
    }

    /// Named locals in scope in frame `frame` (0 = innermost) of the paused
    /// call, in declaration order. `None` if nothing is paused or the frame
    /// does not exist.
    pub(crate) fn paused_locals<C>(
        &self,
        module: &Module<C>,
        frame: usize,
    ) -> Option<Vec<Variable>> {
        let s = self.suspended.as_ref()?;
        let (func, pc, base) = if frame == 0 {
            (s.pos.cur, s.at, s.pos.base)
        } else {
            let fr = s.frames.get(s.frames.len().checked_sub(frame)?)?;
            (
                fr.func,
                (fr.pc as usize).saturating_sub(1),
                fr.base as usize,
            )
        };
        let f = module.functions.get(func as usize)?;
        let pc = u32::try_from(pc).ok()?;
        let mut out = Vec::new();
        for l in &f.locals {
            // Names starting with a space are compiler-made (a lambda's
            // own value): not variables of the script.
            if l.start <= pc && pc < l.end && !l.name.starts_with(' ') {
                let value = s
                    .regs
                    .get(base + usize::from(l.reg))
                    .cloned()
                    .unwrap_or_default();
                let ty =
                    l.ty.as_ref()
                        .map_or_else(|| value.kind_name().to_string(), ToString::to_string);
                out.push(Variable {
                    name: l.name.to_string(),
                    ty,
                    value,
                });
            }
        }
        Some(out)
    }

    /// The interpreter loop, starting at `pos`. `DEBUG` selects the copy
    /// that can watch source lines for breakpoints and steps (`watch`) and
    /// records calls while call profiling is on.
    #[allow(
        clippy::too_many_lines,
        clippy::cast_possible_truncation,
        clippy::too_many_arguments
    )]
    fn interpret<C, const DEBUG: bool>(
        &mut self,
        module: &Module<C>,
        globals: &mut [Value],
        self_entity: u64,
        ctx: &mut C,
        meter: &mut Meter,
        pos: Pos,
        deferred: Option<String>,
        pause_on_error: bool,
        watch: bool,
    ) -> Result<Exit, RuntimeError> {
        // While breakpoints are set (or a step is pending) every call of
        // this VM stays in this loop (no native code, no fast loop), so
        // emitted signals carry the emitting stack: a stop in a function a
        // signal called can show the emitter's lines, whichever script
        // emitted it.
        let debugging = self.debugger.as_ref().is_some_and(|d| d.is_armed());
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
            debugger,
            suspended: _,
            nested,
            depth_base,
            profile,
            co,
            in_coroutine,
            pausable,
            yielded: _,
            frame: _,
        } = self;
        let nested = *nested;
        let in_coroutine = *in_coroutine;
        let pausable = *pausable && !nested;
        // The limit (for messages), and the frames this run may still push
        // on top of what is below it (for the checks).
        let max_depth = config.max_call_depth.max(1);
        let depth_limit = max_depth.saturating_sub(*depth_base).max(1);
        // Frame bookkeeping stores register indices as `u32`.
        let max_regs = config.max_registers.min(u32::MAX as usize);
        let mut budget = meter.fuel;
        // The native-code tier is off for debuggable calls, calls that
        // pause on errors (both need every instruction in this loop) and
        // while the debugger is armed (see `debugging`).
        let jit_mode = if DEBUG || pause_on_error || debugging {
            JitMode::Off
        } else {
            config.jit
        };
        let jit_step = crate::jit::call_step(jit_mode);
        let tick_interval = crate::jit::tick_interval(jit_mode);
        let mut ticks = tick_interval;
        // Poll the JIT at the next loop iteration (a call target that may
        // be hot, or a loop header after enough back-edges).
        let mut jit_poll = crate::jit::ENABLED
            && jit_step != 0
            && pos.pc == 0
            && !module.jit.never_native(pos.cur as usize);
        // Set while a container slot is emptied for an in-place update
        // (`ClearGlobal`/`ClearIndex`/`ClearMapValue`) until the updated
        // value is written back (`SetGlobal`/`SetIndex`/`SetMap`). Faults
        // must not happen in that window — the slot would keep `unit` — so
        // the instruction budget may overrun by the few instructions of the
        // write-back sequence, and allocation faults are deferred to its
        // end. A pause inside the window keeps both across the pause.
        let mut critical = pos.critical;
        let mut deferred: Option<String> = deferred;
        // Line of the current frame the debugger last looked at.
        let mut dbg_line = pos.line;
        // The debugger is only read in the loop (a pause clears the step
        // once the call is parked). The breakpoint lines of the current
        // function's file are looked up when the function changes, so a
        // new line costs an integer lookup.
        let dbg: Option<&Debugger> = if DEBUG && watch {
            debugger.as_deref()
        } else {
            None
        };
        let step = dbg.and_then(|d| d.step);

        let Some(mut f) = module.functions.get(pos.cur as usize) else {
            return Err(RuntimeError::new(
                format!("internal error: function #{} does not exist", pos.cur),
                &module.path,
            ));
        };
        let mut cur = pos.cur;
        let mut base = pos.base;
        // The current frame's registers, as a fixed-size window: register
        // operands are `u16`, so indexing it needs no bounds check (see
        // `window`).
        let Some(mut regs) = window(regs_vec, base) else {
            return Err(RuntimeError::new(
                "internal error: register window out of range",
                &module.path,
            ));
        };
        let mut pc = pos.pc;
        let mut code: &[Instr] = &f.code;
        let mut bp_lines = dbg.and_then(|d| d.lines_in(&f.path));
        // File of `bp_lines`: most calls stay in one file, so the lookup is
        // repeated only when a call crosses into another (imported) file.
        let mut bp_path: &Rc<str> = &f.path;

        // Raises a runtime error at the current instruction. The work is done
        // in a cold, out-of-line function to keep the dispatch loop small.
        macro_rules! fault {
            ($msg:expr) => {{
                meter.fuel = budget;
                *last_instructions = meter.used();
                return raise(
                    module,
                    regs_vec,
                    frames,
                    cur,
                    pc,
                    base,
                    pause_on_error,
                    nested,
                    $msg,
                );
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
                regs[$r as usize]
            };
        }
        // Writes a register (see `put`).
        macro_rules! set {
            ($r:expr, $v:expr) => {{
                let v = $v;
                put(&mut reg!($r), v)
            }};
        }
        // Writes a plain-data result of variant `$R` into a register. When
        // the register already holds that variant (temporaries and locals
        // keep their type), only the payload is stored, in place.
        macro_rules! set_typed {
            ($r:expr, $R:ident, $v:expr) => {{
                let v = $v;
                match &mut reg!($r) {
                    Value::$R(slot) => *slot = v,
                    slot => put(slot, Value::$R(v)),
                }
            }};
        }
        // Typed binary operation: both operands must hold the given variants.
        macro_rules! bin {
            ($dst:expr, $a:expr, $b:expr, $A:ident, $B:ident, |$x:ident, $y:ident| Value::$R:ident($out:expr)) => {{
                let v = match (&reg!($a), &reg!($b)) {
                    (Value::$A($x), Value::$B($y)) => {
                        let ($x, $y) = (*$x, *$y);
                        $out
                    }
                    _ => fault!(TYPE_FAULT),
                };
                set_typed!($dst, $R, v);
            }};
        }
        macro_rules! un {
            ($dst:expr, $src:expr, $A:ident, |$x:ident| Value::$R:ident($out:expr)) => {{
                let v = match &reg!($src) {
                    Value::$A($x) => {
                        let $x = *$x;
                        $out
                    }
                    _ => fault!(TYPE_FAULT),
                };
                set_typed!($dst, $R, v);
            }};
        }

        // Fused compare-and-branch: jumps to `target` if `a <op> b` equals
        // `when`.
        macro_rules! jcmp {
            ($a:expr, $b:expr, $A:ident, $target:expr, $when:expr, $op:tt) => {{
                let holds = match (&reg!($a), &reg!($b)) {
                    (Value::$A(x), Value::$A(y)) => *x $op *y,
                    _ => fault!(TYPE_FAULT),
                };
                if holds == $when {
                    pc = $target as usize;
                }
            }};
        }
        // Fused compare-and-branch with an immediate `int`; jumps unless
        // `a <op> imm`.
        macro_rules! jimm {
            ($a:expr, $imm:expr, $target:expr, $op:tt) => {{
                let holds = match &reg!($a) {
                    Value::Int(x) => *x $op i64::from($imm),
                    _ => fault!(TYPE_FAULT),
                };
                if !holds {
                    pc = $target as usize;
                }
            }};
        }
        // Fused compare-and-branch with a float constant; jumps to `target`
        // if `a <op> fconsts[k]` equals `when`.
        macro_rules! jk {
            ($a:expr, $k:expr, $target:expr, $when:expr, $op:tt) => {{
                let Some(&c) = f.fconsts.get($k as usize) else {
                    fault!("internal error: invalid constant index");
                };
                let holds = match &reg!($a) {
                    Value::Float(x) => *x $op c,
                    _ => fault!(TYPE_FAULT),
                };
                if holds == $when {
                    pc = $target as usize;
                }
            }};
        }

        // Operation on an `$A` with a constant from the function's
        // `$pool` (`fconsts` or `iconsts`).
        macro_rules! kop {
            ($pool:ident, $dst:expr, $a:expr, $k:expr, $A:ident, |$x:ident, $c:ident| Value::$R:ident($out:expr)) => {{
                let Some(&$c) = f.$pool.get($k as usize) else {
                    fault!("internal error: invalid constant index");
                };
                un!($dst, $a, $A, |$x| Value::$R($out))
            }};
        }

        // Float operation with a constant from the function's float pool.
        macro_rules! fk {
            ($dst:expr, $a:expr, $k:expr, |$x:ident, $c:ident| Value::$R:ident($out:expr)) => {{
                let Some(&$c) = f.fconsts.get($k as usize) else {
                    fault!("internal error: invalid constant index");
                };
                un!($dst, $a, Float, |$x| Value::$R($out))
            }};
        }

        loop {
            // Hot functions run as machine code (see `jit`), entered at
            // their start or at a loop header; they come back here when
            // they return or at a side exit.
            if crate::jit::ENABLED && !DEBUG && jit_poll && !critical {
                jit_poll = false;
                #[cfg(spark_jit)]
                {
                    let outcome = crate::jit::enter(
                        crate::jit::Entry {
                            module,
                            regs: regs_vec,
                            frames,
                            globals: &mut *globals,
                            ctx: &mut *ctx,
                            meter: &mut *meter,
                            rng: &mut *rng,
                            print_handler: &mut *print_handler,
                            output: &mut *output,
                            outbox: &mut *outbox,
                            co: &mut *co,
                            self_entity,
                            max_depth: depth_limit,
                            call_depth_max: max_depth,
                            max_regs,
                            mode: jit_mode,
                            critical: &mut critical,
                            deferred: &mut deferred,
                        },
                        cur,
                        pc,
                        base,
                        budget,
                        pc != 0,
                    );
                    match outcome {
                        crate::jit::Outcome::NotEntered => {}
                        crate::jit::Outcome::Returned { value, fuel } => {
                            budget = fuel;
                            let Some(caller) = frames.pop() else {
                                meter.fuel = budget;
                                *last_instructions = meter.used();
                                return Ok(Exit::Done(value));
                            };
                            let Some(cf) = module.functions.get(caller.func as usize) else {
                                fault!("internal error: invalid return frame");
                            };
                            cur = caller.func;
                            f = cf;
                            code = &cf.code;
                            base = caller.base as usize;
                            pc = caller.pc as usize;
                            regs = match window(regs_vec, base) {
                                Some(w) => w,
                                None => fault!("internal error: register window out of range"),
                            };
                            put(&mut regs[usize::from(caller.ret)], value);
                        }
                        crate::jit::Outcome::Exited {
                            func,
                            pc: at,
                            base: b,
                            fuel,
                            fault,
                        } => {
                            budget = fuel;
                            let Some(cf) = module.functions.get(func as usize) else {
                                fault!("internal error: invalid side exit");
                            };
                            cur = func;
                            f = cf;
                            code = &cf.code;
                            base = b;
                            pc = at;
                            if let Some(e) = fault {
                                fault!(e);
                            }
                        }
                    }
                    regs = match window(regs_vec, base) {
                        Some(w) => w,
                        None => fault!("internal error: register window out of range"),
                    };
                }
            }
            // Ordinary instructions run in the fast loop; it returns at the
            // first one that needs this loop (see `fast`). It does not watch
            // lines, so debuggable calls stay here, as does everything while
            // the debugger is armed (signals then record where they were
            // emitted), and write-back sequences (`critical`) end in this
            // loop too.
            if !DEBUG && !critical && !debugging {
                let mut m = fast::Machine {
                    regs: regs_vec,
                    frames,
                    module,
                    globals,
                    ctx,
                    meter,
                    rng,
                    self_entity,
                    max_depth: depth_limit,
                    max_regs,
                    at: fast::Cursor {
                        f,
                        cur,
                        base,
                        pc,
                        budget,
                        fault: None,
                    },
                    jit_step,
                    ticks,
                    tick_interval,
                    jit_poll: false,
                };
                fast::run(&mut m);
                ticks = m.ticks;
                let poll = m.jit_poll;
                let at = m.at;
                (f, cur, base, pc, budget) = (at.f, at.cur, at.base, at.pc, at.budget);
                code = &f.code;
                regs = match window(regs_vec, base) {
                    Some(w) => w,
                    None => fault!("internal error: register window out of range"),
                };
                if let Some(e) = at.fault {
                    fault!(e);
                }
                if poll {
                    jit_poll = true;
                    continue;
                }
            }
            // The implicit return at the end of a function belongs to no
            // statement: stepping past the last line leaves the function.
            // The builtin script functions (`items.map(f)`) are not the
            // user's code: steps go through them to the callbacks.
            if DEBUG
                && let Some(span) = f.spans.get(pc)
                && span.line != dbg_line
                && !(pc + 1 == code.len() && matches!(code.get(pc), Some(Instr::ReturnUnit)))
                && &*f.path != crate::check::prelude::BUILTIN_PATH
            {
                dbg_line = span.line;
                let breakpoint = bp_lines.is_some_and(|l| l.contains(&dbg_line));
                if let Some(reason) = line_pause(step, breakpoint, frames.len()) {
                    meter.fuel = budget;
                    return Ok(Exit::Pause(Box::new(PausePoint {
                        pos: Pos {
                            cur,
                            pc,
                            base,
                            critical,
                            line: dbg_line,
                        },
                        deferred: deferred.take(),
                        at: pc,
                        reason,
                        awaiting: None,
                    })));
                }
            }
            let Some(instr) = code.get(pc) else {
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

            match *instr {
                Instr::Move { dst, src } => {
                    let v = reg!(src).clone();
                    set!(dst, v);
                }
                Instr::LoadInt { dst, value } => set!(dst, Value::Int(i64::from(value))),
                Instr::LoadBool { dst, value } => set!(dst, Value::Bool(value)),
                Instr::LoadConst { dst, idx } => match f.consts.get(idx as usize) {
                    Some(v) => set!(dst, v.clone()),
                    None => fault!("internal error: invalid constant index"),
                },
                Instr::LoadSelf { dst } => set!(dst, Value::Entity(self_entity)),
                Instr::GetGlobal { dst, idx } => match globals.get(idx as usize) {
                    Some(v) => set!(dst, v.clone()),
                    None => fault!("internal error: invalid global index"),
                },
                Instr::SetGlobal { idx, src } => {
                    let v = reg!(src).clone();
                    match globals.get_mut(idx as usize) {
                        Some(slot) => put(slot, v),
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
                    set!(dst, Value::Int(if left { x << n } else { x >> n }));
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
                    let q = if is_div {
                        x.wrapping_div(y)
                    } else {
                        x.wrapping_rem(y)
                    };
                    set!(dst, Value::Int(q));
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
                    set!(dst, Value::Bool(equal == matches!(instr, Instr::Eq { .. })));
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
                    let v = metered!(concat(&reg!(a), &reg!(b), meter));
                    set!(dst, v);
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
                Instr::MulIntK { dst, a, k } => {
                    kop!(iconsts, dst, a, k, Int, |x, c| Value::Int(
                        x.wrapping_mul(c)
                    ));
                }
                Instr::DivIntK { dst, a, k } => {
                    kop!(iconsts, dst, a, k, Int, |x, c| Value::Int(match c {
                        0 => fault!("integer division by zero"),
                        c => x.wrapping_div(c),
                    }));
                }
                Instr::RemIntK { dst, a, k } => {
                    kop!(iconsts, dst, a, k, Int, |x, c| Value::Int(match c {
                        0 => fault!("integer remainder by zero"),
                        c => x.wrapping_rem(c),
                    }));
                }
                Instr::MulVec2FloatK { dst, a, k } => {
                    kop!(fconsts, dst, a, k, Vec2, |x, c| Value::Vec2(x * (c as f32)));
                }
                Instr::DivVec2FloatK { dst, a, k } => {
                    kop!(fconsts, dst, a, k, Vec2, |x, c| Value::Vec2(x / (c as f32)));
                }
                Instr::MulVec3FloatK { dst, a, k } => {
                    kop!(fconsts, dst, a, k, Vec3, |x, c| Value::Vec3(x * (c as f32)));
                }
                Instr::DivVec3FloatK { dst, a, k } => {
                    kop!(fconsts, dst, a, k, Vec3, |x, c| Value::Vec3(x / (c as f32)));
                }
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
                        Some(x) => set!(dst, Value::Float(f64::from(x))),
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
                        Value::Quat(q) => match comp {
                            0 => set_f32(&mut q.x, x),
                            1 => set_f32(&mut q.y, x),
                            2 => set_f32(&mut q.z, x),
                            3 => set_f32(&mut q.w, x),
                            _ => false,
                        },
                        _ => false,
                    };
                    if !ok {
                        fault!(TYPE_FAULT);
                    }
                }

                Instr::NewArray { dst, start, count } => {
                    let v = metered!(new_array(&regs[..], start, count, meter));
                    set!(dst, v);
                }
                Instr::GetIndex { dst, arr, idx } => {
                    let r = get_index(&reg!(arr), &reg!(idx));
                    match r {
                        Ok(v) => set!(dst, v),
                        Err(e) => fault!(e),
                    }
                }
                Instr::SetIndex { arr, idx, src } => {
                    let v = reg!(src).clone();
                    let r = set_index(&reg!(arr), &reg!(idx), v);
                    if let Err(e) = r {
                        fault!(e);
                    }
                    end_critical!();
                }

                Instr::GetIndexField {
                    dst,
                    arr,
                    idx,
                    field,
                } => {
                    let r = get_index_field(&reg!(arr), &reg!(idx), field);
                    match r {
                        Ok(v) => set!(dst, v),
                        Err(e) => fault!(e),
                    }
                }
                Instr::SetIndexField {
                    arr,
                    idx,
                    field,
                    src,
                } => {
                    let v = reg!(src).clone();
                    meter.fuel = budget;
                    let r = set_index_field(
                        &reg!(arr),
                        &reg!(idx),
                        field,
                        v,
                        meter,
                        critical,
                        &mut deferred,
                    );
                    budget = meter.fuel;
                    if let Err(e) = r {
                        fault!(e);
                    }
                    end_critical!();
                }
                Instr::ClearIndexField { arr, idx, field } => {
                    meter.fuel = budget;
                    let r = set_index_field(
                        &reg!(arr),
                        &reg!(idx),
                        field,
                        Value::Unit,
                        meter,
                        critical,
                        &mut deferred,
                    );
                    budget = meter.fuel;
                    match r {
                        Ok(()) => critical = true,
                        Err(e) => fault!(e),
                    }
                }
                Instr::GetGlobalIndex { dst, glob, idx } => {
                    let r = match globals.get(glob as usize) {
                        Some(arr) => get_index(arr, &reg!(idx)),
                        None => Err("internal error: invalid global index".to_string()),
                    };
                    match r {
                        Ok(v) => set!(dst, v),
                        Err(e) => fault!(e),
                    }
                }
                Instr::GetGlobalIndexField {
                    dst,
                    glob,
                    idx,
                    field,
                } => {
                    let r = match globals.get(glob as usize) {
                        Some(arr) => get_index_field(arr, &reg!(idx), field),
                        None => Err("internal error: invalid global index".to_string()),
                    };
                    match r {
                        Ok(v) => set!(dst, v),
                        Err(e) => fault!(e),
                    }
                }
                Instr::SetGlobalIndexField {
                    glob,
                    idx,
                    field,
                    src,
                } => {
                    let v = reg!(src).clone();
                    meter.fuel = budget;
                    let r = match globals.get(glob as usize) {
                        Some(arr) => set_index_field(
                            arr,
                            &reg!(idx),
                            field,
                            v,
                            meter,
                            critical,
                            &mut deferred,
                        ),
                        None => Err("internal error: invalid global index".to_string()),
                    };
                    budget = meter.fuel;
                    if let Err(e) = r {
                        fault!(e);
                    }
                    end_critical!();
                }
                Instr::ClearGlobalIndexField { glob, idx, field } => {
                    meter.fuel = budget;
                    let r = match globals.get(glob as usize) {
                        Some(arr) => set_index_field(
                            arr,
                            &reg!(idx),
                            field,
                            Value::Unit,
                            meter,
                            critical,
                            &mut deferred,
                        ),
                        None => Err("internal error: invalid global index".to_string()),
                    };
                    budget = meter.fuel;
                    match r {
                        Ok(()) => critical = true,
                        Err(e) => fault!(e),
                    }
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
                Instr::JumpUnlessLtInt { a, b, target } => jcmp!(a, b, Int, target, false, <),
                Instr::JumpUnlessLeInt { a, b, target } => jcmp!(a, b, Int, target, false, <=),
                Instr::JumpUnlessEqInt { a, b, target } => jcmp!(a, b, Int, target, false, ==),
                Instr::JumpUnlessNeInt { a, b, target } => jcmp!(a, b, Int, target, false, !=),
                Instr::JumpUnlessLtIntImm { a, imm, target } => jimm!(a, imm, target, <),
                Instr::JumpUnlessLeIntImm { a, imm, target } => jimm!(a, imm, target, <=),
                Instr::JumpUnlessGtIntImm { a, imm, target } => jimm!(a, imm, target, >),
                Instr::JumpUnlessGeIntImm { a, imm, target } => jimm!(a, imm, target, >=),
                Instr::JumpUnlessEqIntImm { a, imm, target } => jimm!(a, imm, target, ==),
                Instr::JumpUnlessNeIntImm { a, imm, target } => jimm!(a, imm, target, !=),
                Instr::JumpUnlessLtFloat { a, b, target } => jcmp!(a, b, Float, target, false, <),
                Instr::JumpUnlessLeFloat { a, b, target } => jcmp!(a, b, Float, target, false, <=),
                Instr::JumpUnlessEqFloat { a, b, target } => jcmp!(a, b, Float, target, false, ==),
                Instr::JumpUnlessNeFloat { a, b, target } => jcmp!(a, b, Float, target, false, !=),
                Instr::JumpUnlessLtFloatK { a, k, target } => jk!(a, k, target, false, <),
                Instr::JumpUnlessLeFloatK { a, k, target } => jk!(a, k, target, false, <=),
                Instr::JumpUnlessGtFloatK { a, k, target } => jk!(a, k, target, false, >),
                Instr::JumpUnlessGeFloatK { a, k, target } => jk!(a, k, target, false, >=),
                Instr::JumpIfLtFloat { a, b, target } => jcmp!(a, b, Float, target, true, <),
                Instr::JumpIfLeFloat { a, b, target } => jcmp!(a, b, Float, target, true, <=),
                Instr::JumpIfLtFloatK { a, k, target } => jk!(a, k, target, true, <),
                Instr::JumpIfLeFloatK { a, k, target } => jk!(a, k, target, true, <=),
                Instr::JumpIfGtFloatK { a, k, target } => jk!(a, k, target, true, >),
                Instr::JumpIfGeFloatK { a, k, target } => jk!(a, k, target, true, >=),
                Instr::ForPrep { counter, target } => {
                    let c = counter as usize;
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
                    let c = counter as usize;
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
                Instr::ForEach { base: b, target } => match for_each(&mut regs[..], b) {
                    Ok(true) => {}
                    Ok(false) => pc = target as usize,
                    Err(e) => fault!(e),
                },

                Instr::Call {
                    func: callee_idx,
                    args,
                    dst,
                } => {
                    if frames.len() + 1 >= depth_limit {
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
                    frames.push(Frame {
                        func: cur,
                        pc: pc as u32,
                        base: base as u32,
                        ret: dst,
                    });
                    regs = match window(regs_vec, new_base) {
                        Some(w) => w,
                        None => fault!("internal error: register window out of range"),
                    };
                    cur = u32::from(callee_idx);
                    f = callee;
                    code = &callee.code;
                    base = new_base;
                    pc = 0;
                    if DEBUG && let Some(p) = profile.as_deref_mut() {
                        p.enter(&callee.name, &callee.path);
                    }
                    if crate::jit::ENABLED
                        && jit_step != 0
                        && module.jit.call_heat(usize::from(callee_idx), jit_step)
                    {
                        jit_poll = true;
                    }
                    if DEBUG {
                        dbg_line = 0;
                        if !Rc::ptr_eq(bp_path, &f.path) {
                            bp_path = &f.path;
                            bp_lines = dbg.and_then(|d| d.lines_in(&f.path));
                        }
                    }
                }
                Instr::CallHost { import, args, dst } => {
                    let r = match module.imports.get(import as usize) {
                        // While the debugger is armed a signal tells the
                        // host where it was emitted (shown when a function
                        // it calls stops).
                        Some(imp) if debugging && imp.is_emit() => {
                            let site = build_error(
                                module,
                                frames,
                                cur,
                                pc.saturating_sub(1),
                                String::new(),
                            )
                            .trace;
                            call_host_at(imp, ctx, &regs[..], args, &site, None)
                        }
                        // In a debuggable call while the debugger is armed
                        // (otherwise nothing can stop the called function,
                        // and the fast loop and native code run this call
                        // too) the function a handle calls may pause on
                        // the host's VM: this call then pauses here,
                        // waiting for its result.
                        Some(imp) if pausable && debugging && imp.is_handle_call() => {
                            let site = build_error(
                                module,
                                frames,
                                cur,
                                pc.saturating_sub(1),
                                String::new(),
                            )
                            .trace;
                            let r =
                                call_host_at(imp, ctx, &regs[..], args, &site, debugger.as_deref());
                            if matches!(&r, Err(e) if e == crate::debug::PAUSED_IN_CALL) {
                                meter.fuel = budget;
                                return Ok(Exit::Pause(Box::new(PausePoint {
                                    pos: Pos {
                                        cur,
                                        pc,
                                        base,
                                        critical,
                                        // The calling line (also when this
                                        // run did not watch lines): a step
                                        // after the call stops at the next.
                                        line: f
                                            .spans
                                            .get(pc.saturating_sub(1))
                                            .map_or(dbg_line, |s| s.line),
                                    },
                                    deferred: deferred.take(),
                                    at: pc.saturating_sub(1),
                                    reason: PauseReason::Step,
                                    awaiting: Some(base + usize::from(dst)),
                                })));
                            }
                            r
                        }
                        Some(imp) => call_host(imp, ctx, &regs[..], args),
                        None => Err("internal error: invalid host import".to_string()),
                    };
                    match r {
                        Ok(v) => set!(dst, v),
                        Err(e) => fault!(e),
                    }
                }
                Instr::CallBuiltin { builtin, args, dst } => {
                    let start = args as usize;
                    let v = metered!(builtins::exec(
                        builtin,
                        regs.get(start..).unwrap_or(&[]),
                        rng,
                        meter
                    ));
                    set!(dst, v);
                }
                Instr::CallBuiltin1 { builtin, dst, src } => {
                    // The hottest one-argument builtins skip the dispatcher.
                    let v = match (builtin, &reg!(src)) {
                        (Builtin::Sqrt, Value::Float(x)) => Ok(Value::Float(x.sqrt())),
                        (Builtin::ArrayLen, Value::Array(items)) => items
                            .try_borrow()
                            .map(|items| Value::Int(i64::try_from(items.len()).unwrap_or(i64::MAX)))
                            .map_err(|_| builtins::borrow_err()),
                        _ => {
                            meter.fuel = budget;
                            let r = builtins::exec(
                                builtin,
                                std::slice::from_ref(&reg!(src)),
                                rng,
                                meter,
                            );
                            budget = meter.fuel;
                            r
                        }
                    };
                    match v {
                        Ok(v) => set!(dst, v),
                        Err(e) => fault!(e),
                    }
                }
                Instr::CallBuiltin2 { builtin, dst, a, b } => {
                    let argv = [reg!(a).clone(), reg!(b).clone()];
                    let v = metered!(builtins::exec(builtin, &argv, rng, meter));
                    set!(dst, v);
                }
                Instr::ArrayPush { arr, src, take } => {
                    let item = if take {
                        std::mem::take(&mut reg!(src))
                    } else {
                        reg!(src).clone()
                    };
                    metered!(builtins::array_push(Some(&reg!(arr)), item, meter));
                }
                Instr::Print { args, count } => {
                    let start = args as usize;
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
                    set!(dst, v);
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
                                match usize::try_from(*i).ok().filter(|&k| k < len) {
                                    Some(k) => {
                                        // Unboxed elements hold no reference
                                        // to drop: they stay as they are.
                                        if let Array::Values(v) = &mut *items
                                            && let Some(slot) = v.get_mut(k)
                                        {
                                            *slot = Value::Unit;
                                        }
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
                    let v = metered!(new_struct(module, &regs[..], start, ty, meter));
                    set!(dst, v);
                }
                Instr::GetField { dst, src, field } => {
                    let v = match &reg!(src) {
                        Value::Struct(s) => s.fields.get(field as usize).cloned(),
                        Value::Enum(e) => e.payload.get(field as usize).cloned(),
                        _ => None,
                    };
                    match v {
                        Some(v) => set!(dst, v),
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
                        Value::Struct(s) => {
                            match StructValue::make_mut(s).get_mut(field as usize) {
                                Some(slot) => {
                                    put(slot, v);
                                    true
                                }
                                None => false,
                            }
                        }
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
                        Value::Struct(s) => {
                            match StructValue::make_mut(s).get_mut(field as usize) {
                                Some(slot) => {
                                    *slot = Value::Unit;
                                    true
                                }
                                None => false,
                            }
                        }
                        _ => false,
                    };
                    if !ok {
                        fault!(TYPE_FAULT);
                    }
                }
                Instr::NewVariant { dst, start, ctor } => {
                    let v = metered!(new_variant(module, &regs[..], start, ctor, meter));
                    set!(dst, v);
                }
                Instr::GetTag { dst, src } => match &reg!(src) {
                    Value::Enum(e) => set!(dst, Value::Int(i64::from(e.tag))),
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
                    let v = metered!(new_map(&regs[..], start, count, meter));
                    set!(dst, v);
                }
                Instr::GetMap { dst, map, key } => match get_map(&reg!(map), &reg!(key)) {
                    Ok(v) => set!(dst, v),
                    Err(e) => fault!(e),
                },
                Instr::MapHas { dst, map, key } => match map_has(&reg!(map), &reg!(key)) {
                    Some(b) => set_typed!(dst, Bool, b),
                    None => {
                        let e = map_fault(&reg!(map), &reg!(key), false);
                        fault!(e)
                    }
                },
                Instr::MapGetOr { dst, map, key } => match map_lookup(&reg!(map), &reg!(key)) {
                    Some(Some(v)) => set!(dst, v),
                    Some(None) => {
                        let default = reg!(key + 1).clone();
                        set!(dst, default);
                    }
                    None => {
                        let e = map_fault(&reg!(map), &reg!(key), false);
                        fault!(e)
                    }
                },
                Instr::MapRemove { dst, map, key } => match map_remove(&reg!(map), &reg!(key)) {
                    Some(b) => set_typed!(dst, Bool, b),
                    None => {
                        let e = map_fault(&reg!(map), &reg!(key), true);
                        fault!(e)
                    }
                },
                Instr::SetMap { map, key, src } => {
                    let v = reg!(src).clone();
                    let Value::Map(m) = &reg!(map) else {
                        fault!(TYPE_FAULT);
                    };
                    let m = Rc::clone(m);
                    metered!(builtins::map_set(&m, &reg!(key), v, meter));
                    end_critical!();
                }
                Instr::ClearMapValue { map, key } => {
                    let r = match (&reg!(map), KeyRef::from_value(&reg!(key))) {
                        (Value::Map(m), Some(k)) => match m.try_borrow_mut() {
                            Ok(mut m) => {
                                if let Some(slot) = m.get_mut_ref(k) {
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
                Instr::ForMap { base: b, target } => match for_map(&mut regs[..], b) {
                    Ok(true) => {}
                    Ok(false) => pc = target as usize,
                    Err(e) => fault!(e),
                },
                Instr::ForPrepStep { counter, target } => {
                    let c = counter as usize;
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
                    let c = counter as usize;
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
                    let v = metered!(concat_n(&regs[..], start, count, meter));
                    set!(dst, v);
                }
                Instr::Send { args } => {
                    let s = args as usize;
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
                    let span = f.spans.get(pc - 1).copied();
                    let unset = target == MessageTarget::Entity(crate::INVALID_ENTITY);
                    outbox.push(Message {
                        sender: self_entity,
                        target,
                        value: value.deep_clone(),
                        site: span.map(|s| SendSite {
                            path: f.path.clone(),
                            line: s.line,
                            col: s.col,
                        }),
                        trace: if debugging {
                            build_error(module, frames, cur, pc - 1, String::new()).trace
                        } else {
                            Vec::new()
                        },
                    });
                    // "Pause on errors" stops here too: the call would
                    // silently do nothing. Continuing goes on after it.
                    if unset && pause_on_error {
                        meter.fuel = budget;
                        let err = build_error(
                            module,
                            frames,
                            cur,
                            pc - 1,
                            UNSET_TARGET_WARNING.to_string(),
                        );
                        return Ok(Exit::Pause(Box::new(PausePoint {
                            pos: Pos {
                                cur,
                                pc,
                                base,
                                critical,
                                line: span.map_or(0, |s| s.line),
                            },
                            deferred: deferred.take(),
                            at: pc - 1,
                            reason: PauseReason::Warning(err),
                            awaiting: None,
                        })));
                    }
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
                        site: None,
                        trace: if debugging {
                            build_error(module, frames, cur, pc - 1, String::new()).trace
                        } else {
                            Vec::new()
                        },
                    });
                }

                Instr::Wait { kind, src, sig } => {
                    let (x, n, e) = match &reg!(src) {
                        Value::Float(x) => (*x, 0, 0),
                        Value::Int(n) => (0.0, *n, 0),
                        Value::Entity(e) => (0.0, 0, *e),
                        _ => fault!(TYPE_FAULT),
                    };
                    let wait = match WaitKind::from_code(kind) {
                        Some(WaitKind::Seconds | WaitKind::Realtime) if !x.is_finite() => {
                            fault!(format!("`wait` needs a finite number of seconds, got {x}"));
                        }
                        Some(WaitKind::Seconds) => Wait::Seconds(x.max(0.0)),
                        Some(WaitKind::Realtime) => Wait::Realtime(x.max(0.0)),
                        Some(WaitKind::Frames) => {
                            Wait::Frames(u64::try_from(n).unwrap_or(0).max(1))
                        }
                        Some(WaitKind::Signal) => {
                            if e == crate::INVALID_ENTITY {
                                fault!(
                                    "`wait_signal` on a handle whose entity is not set (it would wait forever)"
                                );
                            }
                            let Some((script, signal)) = module.wait_signals.get(usize::from(sig))
                            else {
                                fault!("internal error: invalid signal index");
                            };
                            Wait::Signal {
                                entity: e,
                                script: Rc::clone(script),
                                signal: Rc::clone(signal),
                            }
                        }
                        None => fault!("internal error: invalid wait kind"),
                    };
                    if !in_coroutine || nested || critical {
                        fault!(
                            "`wait` can only run in a coroutine: start the function with `start(f)`"
                        );
                    }
                    meter.fuel = budget;
                    *last_instructions = meter.used();
                    let line = f.spans.get(pc - 1).map_or(0, |s| s.line);
                    return Ok(Exit::Yield(Box::new(YieldPoint {
                        pos: Pos {
                            cur,
                            pc,
                            base,
                            critical: false,
                            line,
                        },
                        wait,
                    })));
                }
                Instr::StartCo { func, args, dst } => {
                    let Some(callee) = module.functions.get(usize::from(func)) else {
                        fault!("internal error: invalid function index");
                    };
                    let n = callee.params.len();
                    let first = usize::from(args);
                    let Some(window) = regs.get(first..first + n) else {
                        fault!("internal error: register out of range");
                    };
                    let values: Vec<Value> = window.to_vec();
                    metered!(meter.alloc(n * size_of::<Value>()));
                    match co.start(u32::from(func), values) {
                        Ok(id) => set!(dst, Value::Int(id)),
                        Err(e) => fault!(e),
                    }
                }
                Instr::CoOp { op, dst, src } => {
                    let id = match &reg!(src) {
                        Value::Int(i) => *i,
                        _ => 0,
                    };
                    match CoOp::from_code(op) {
                        Some(CoOp::Running) => match co.running(id) {
                            Ok(b) => set!(dst, Value::Bool(b)),
                            Err(e) => fault!(e),
                        },
                        Some(CoOp::Stop) => {
                            if let Err(e) = co.stop(id) {
                                fault!(e);
                            }
                        }
                        Some(CoOp::StopAll) => {
                            co.stop_all();
                        }
                        None => fault!("internal error: invalid coroutine operation"),
                    }
                }
                Instr::CheckSame { a, b } => {
                    let same = match (&reg!(a), &reg!(b)) {
                        (Value::Struct(x), Value::Struct(y)) => Rc::ptr_eq(x, y),
                        (Value::Enum(x), Value::Enum(y)) => Rc::ptr_eq(x, y),
                        _ => false,
                    };
                    if !same {
                        fault!(CHECK_SAME_FAULT);
                    }
                }

                Instr::Return { src } => {
                    if DEBUG && let Some(p) = profile.as_deref_mut() {
                        p.exit();
                    }
                    let v = std::mem::take(&mut reg!(src));
                    if let Some(caller) = finish_frame(regs, frames, f) {
                        let Some(cf) = module.functions.get(caller.func as usize) else {
                            fault!("internal error: invalid return frame");
                        };
                        cur = caller.func;
                        f = cf;
                        code = &cf.code;
                        base = caller.base as usize;
                        regs = match window(regs_vec, base) {
                            Some(w) => w,
                            None => fault!("internal error: register window out of range"),
                        };
                        put(&mut regs[usize::from(caller.ret)], v);
                        pc = caller.pc as usize;
                        if DEBUG {
                            // The rest of the calling line does not stop again.
                            dbg_line = cf.spans.get(pc.wrapping_sub(1)).map_or(0, |s| s.line);
                            if !Rc::ptr_eq(bp_path, &f.path) {
                                bp_path = &f.path;
                                bp_lines = dbg.and_then(|d| d.lines_in(&f.path));
                            }
                            // A step that leaves the function stops at the
                            // call site, like Rider's and Visual Studio's.
                            if let Some(reason) = return_pause(step, frames.len())
                                && dbg_line != 0
                                && &*f.path != crate::check::prelude::BUILTIN_PATH
                            {
                                meter.fuel = budget;
                                return Ok(Exit::Pause(Box::new(PausePoint {
                                    pos: Pos {
                                        cur,
                                        pc,
                                        base,
                                        critical,
                                        line: dbg_line,
                                    },
                                    deferred: deferred.take(),
                                    at: pc.wrapping_sub(1),
                                    reason,
                                    awaiting: None,
                                })));
                            }
                        }
                    } else {
                        meter.fuel = budget;
                        *last_instructions = meter.used();
                        return Ok(Exit::Done(v));
                    }
                }
                Instr::ReturnUnit => {
                    if DEBUG && let Some(p) = profile.as_deref_mut() {
                        p.exit();
                    }
                    if let Some(caller) = finish_frame(regs, frames, f) {
                        let Some(cf) = module.functions.get(caller.func as usize) else {
                            fault!("internal error: invalid return frame");
                        };
                        cur = caller.func;
                        f = cf;
                        code = &cf.code;
                        base = caller.base as usize;
                        regs = match window(regs_vec, base) {
                            Some(w) => w,
                            None => fault!("internal error: register window out of range"),
                        };
                        put(&mut regs[usize::from(caller.ret)], Value::Unit);
                        pc = caller.pc as usize;
                        if DEBUG {
                            // The rest of the calling line does not stop again.
                            dbg_line = cf.spans.get(pc.wrapping_sub(1)).map_or(0, |s| s.line);
                            if !Rc::ptr_eq(bp_path, &f.path) {
                                bp_path = &f.path;
                                bp_lines = dbg.and_then(|d| d.lines_in(&f.path));
                            }
                            // A step that leaves the function stops at the
                            // call site, like Rider's and Visual Studio's.
                            if let Some(reason) = return_pause(step, frames.len())
                                && dbg_line != 0
                                && &*f.path != crate::check::prelude::BUILTIN_PATH
                            {
                                meter.fuel = budget;
                                return Ok(Exit::Pause(Box::new(PausePoint {
                                    pos: Pos {
                                        cur,
                                        pc,
                                        base,
                                        critical,
                                        line: dbg_line,
                                    },
                                    deferred: deferred.take(),
                                    at: pc.wrapping_sub(1),
                                    reason,
                                    awaiting: None,
                                })));
                            }
                        }
                    } else {
                        meter.fuel = budget;
                        *last_instructions = meter.used();
                        return Ok(Exit::Done(Value::Unit));
                    }
                }
            }
        }
    }
}

/// The VM state a nested run ([`call_nested`]) works on: the pieces of
/// the suspended interpreter's [`Vm`] that machine code holds as raw
/// pointers while it runs.
#[cfg(spark_jit)]
pub(crate) struct NestedVm<'a, C> {
    pub module: &'a Module<C>,
    pub regs: &'a mut Vec<Value>,
    pub globals: &'a mut [Value],
    pub ctx: &'a mut C,
    pub meter: &'a mut Meter,
    pub rng: &'a mut Rng,
    pub print_handler: &'a mut Option<Box<dyn FnMut(&str)>>,
    pub output: &'a mut OutputBuffer,
    pub outbox: &'a mut Vec<Message>,
    pub co: &'a mut CoTable,
    pub self_entity: u64,
}

/// How a nested run ended.
#[cfg(spark_jit)]
pub(crate) enum Nested {
    /// The called function returned this value (its frame is released).
    Done(Value),
    /// A fault at `pc` of `cur` (frame `base`), `pc` past the faulting
    /// instruction as for every interpreter fault; `frames` are the
    /// interpreter frames of the run's callers below it, outermost first
    /// (the called function's caller is not among them).
    Fault {
        cur: u32,
        pc: usize,
        base: usize,
        message: String,
        frames: Vec<Frame>,
    },
}

/// Runs function `func`, whose frame starts at register `base` and whose
/// arguments are in place, in the interpreter until it returns, on behalf
/// of machine code that called it (`jit::helpers::jit_call_interp`).
///
/// The run uses the suspended interpreter's register stack, so registers
/// are dropped and copied on write exactly as if the interpreter had made
/// the call. It must never reallocate that stack (machine code further out
/// holds pointers into it): the caller guarantees that its capacity covers
/// `config.max_registers + WINDOW`, the most `window` can ever grow it to,
/// and a fault leaves both stacks as they are ([`Vm::nested`]). The
/// `depth_base` frames below the call count towards
/// `config.max_call_depth`. Panics are resumed after the borrowed state is put
/// back.
#[cfg(spark_jit)]
pub(crate) fn call_nested<C>(
    n: NestedVm<'_, C>,
    func: u32,
    base: usize,
    config: VmConfig,
    depth_base: usize,
) -> Nested {
    let mut vm = Vm {
        regs: std::mem::take(n.regs),
        frames: Vec::new(),
        config,
        rng: std::mem::replace(n.rng, Rng::new(0)),
        print_handler: n.print_handler.take(),
        output: std::mem::take(n.output),
        last_instructions: 0,
        outbox: std::mem::take(n.outbox),
        message_limit: DEFAULT_MESSAGE_LIMIT,
        debugger: None,
        suspended: None,
        nested: true,
        depth_base,
        profile: None,
        co: std::mem::take(n.co),
        in_coroutine: false,
        pausable: false,
        yielded: None,
        frame: 0,
    };
    let pos = Pos {
        cur: func,
        pc: 0,
        base,
        critical: false,
        line: 0,
    };
    let (module, globals, ctx, meter, self_entity) =
        (n.module, n.globals, n.ctx, n.meter, n.self_entity);
    let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        vm.interpret::<C, false>(
            module,
            globals,
            self_entity,
            ctx,
            meter,
            pos,
            None,
            false,
            false,
        )
    }));
    *n.regs = std::mem::take(&mut vm.regs);
    *n.rng = std::mem::replace(&mut vm.rng, Rng::new(0));
    *n.print_handler = vm.print_handler.take();
    *n.output = std::mem::take(&mut vm.output);
    *n.outbox = std::mem::take(&mut vm.outbox);
    *n.co = std::mem::take(&mut vm.co);
    match r {
        Err(payload) => std::panic::resume_unwind(payload),
        Ok(Ok(Exit::Done(v))) => Nested::Done(v),
        Ok(Ok(Exit::Fault(f))) => Nested::Fault {
            cur: f.cur,
            pc: f.pc,
            base: f.base,
            message: f.message,
            frames: std::mem::take(&mut vm.frames),
        },
        // Neither can happen (no debugger, and internal errors are raised
        // before the run starts); reported as a fault at the call.
        Ok(Ok(Exit::Pause(_) | Exit::Yield(_))) => Nested::Fault {
            cur: func,
            pc: 0,
            base,
            message: "internal error: a nested call paused".to_string(),
            frames: Vec::new(),
        },
        Ok(Err(e)) => Nested::Fault {
            cur: func,
            pc: 0,
            base,
            message: e.message,
            frames: Vec::new(),
        },
    }
}

/// Builds the error for a fault and resets the VM stacks, or (debuggable
/// call with pause-on-error) pauses at the fault with the stacks intact.
/// Kept out of line so that the interpreter loop stays compact.
#[cold]
#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn raise<C>(
    module: &Module<C>,
    regs: &mut Vec<Value>,
    frames: &mut Vec<Frame>,
    cur: u32,
    pc: usize,
    base: usize,
    pause_on_error: bool,
    nested: bool,
    message: impl Into<String>,
) -> Result<Exit, RuntimeError> {
    if nested {
        return Ok(Exit::Fault(Box::new(NestedFault {
            cur,
            pc,
            base,
            message: message.into(),
        })));
    }
    let at = pc.saturating_sub(1);
    let err = build_error(module, frames, cur, at, message.into());
    if pause_on_error {
        return Ok(Exit::Pause(Box::new(PausePoint {
            pos: Pos {
                cur,
                pc,
                base,
                critical: false,
                line: 0,
            },
            deferred: None,
            at,
            reason: PauseReason::Error(err),
            awaiting: None,
        })));
    }
    regs.clear();
    frames.clear();
    Err(err)
}

/// Overwrites a register with `v`. Most writes replace a scalar (the result
/// of earlier arithmetic in the same register), which has no destructor:
/// skipping the drop of the old value keeps the out-of-line `Value` drop
/// glue, and the call to it, out of every arithmetic instruction. Heap
/// values are dropped as usual.
#[inline(always)]
pub(crate) fn put(slot: &mut Value, v: Value) {
    if slot.owns_heap() {
        *slot = v;
    } else {
        // `mem::forget` of a value without a destructor leaks nothing.
        std::mem::forget(std::mem::replace(slot, v));
    }
}
/// Calls host import `imp` with the argument window starting at register
/// `args` (`CallHost`), checking the result against the declared type.
#[inline]
pub(crate) fn call_host<C>(
    imp: &HostImport<C>,
    ctx: &mut C,
    regs: &[Value],
    args: Reg,
) -> Result<Value, String> {
    let start = usize::from(args);
    let result = match regs.get(start..start + imp.argc) {
        Some(argv) => imp.call(ctx, argv),
        None => Err("internal error: argument window out of range".to_string()),
    };
    match result {
        Ok(v) if v.shallow_matches(&imp.ret) => Ok(v),
        other => host_result_error(imp, other),
    }
}

/// [`call_host`] for a script-handle operation that receives the calling
/// code's stack (`site`).
#[cold]
pub(crate) fn call_host_at<C>(
    imp: &HostImport<C>,
    ctx: &mut C,
    regs: &[Value],
    args: Reg,
    site: &[TraceFrame],
    debugger: Option<&Debugger>,
) -> Result<Value, String> {
    let start = usize::from(args);
    let result = match regs.get(start..start + imp.argc) {
        Some(argv) => imp.call_at(ctx, argv, site, debugger),
        None => Err("internal error: argument window out of range".to_string()),
    };
    match result {
        Ok(v) if v.shallow_matches(&imp.ret) => Ok(v),
        other => host_result_error(imp, other),
    }
}

/// The fault of a host call whose `result` failed or does not have the
/// declared type (the result of a call that was not fine).
#[cold]
#[inline(never)]
pub(crate) fn host_result_error<C>(
    imp: &HostImport<C>,
    result: Result<Value, String>,
) -> Result<Value, String> {
    match result {
        Ok(v) => Err(format!(
            "host function `{}` returned a value of type `{}` but is declared to return `{}`",
            imp.name,
            v.kind_name(),
            imp.ret
        )),
        Err(msg) if imp.is_script() => Err(msg),
        Err(msg) => Err(format!("host function `{}` failed: {msg}", imp.name)),
    }
}

/// `a + b` on strings (`Concat`), charged against the allocation budget.
pub(crate) fn concat(a: &Value, b: &Value, meter: &mut Meter) -> Result<Value, String> {
    let (Value::Str(x), Value::Str(y)) = (a, b) else {
        return Err(TYPE_FAULT.to_string());
    };
    let len = x.len() + y.len();
    if len > MAX_STRING_LEN {
        return Err(format!(
            "string too large ({len} bytes; the limit is {MAX_STRING_LEN})"
        ));
    }
    meter.alloc(len)?;
    Ok(Value::Str(builtins::build_str(|s| {
        s.push_str(x);
        s.push_str(y);
    })))
}

/// The concatenation of the `count` strings from register `start`
/// (`ConcatN`, used by format strings).
pub(crate) fn concat_n(
    regs: &[Value],
    start: Reg,
    count: u16,
    meter: &mut Meter,
) -> Result<Value, String> {
    let s = usize::from(start);
    let Some(parts) = regs.get(s..s + usize::from(count)) else {
        return Err("internal error: format window out of range".to_string());
    };
    let mut len = 0usize;
    for p in parts {
        match p {
            Value::Str(x) => len = len.saturating_add(x.len()),
            _ => return Err(TYPE_FAULT.to_string()),
        }
    }
    if len > MAX_STRING_LEN {
        return Err(format!(
            "string too large ({len} bytes; the limit is {MAX_STRING_LEN})"
        ));
    }
    meter.alloc(len)?;
    Ok(Value::Str(builtins::build_str(|out| {
        for p in parts {
            if let Value::Str(x) = p {
                out.push_str(x);
            }
        }
    })))
}

/// An array of the `count` values from register `start` (`NewArray`).
pub(crate) fn new_array(
    regs: &[Value],
    start: Reg,
    count: u16,
    meter: &mut Meter,
) -> Result<Value, String> {
    let s = usize::from(start);
    let Some(items) = regs.get(s..s + usize::from(count)) else {
        return Err("internal error: element window out of range".to_string());
    };
    let kind = Array::kind_for(items);
    meter.alloc_elems(items.len(), kind.elem_size())?;
    Ok(Value::from_array(Array::from_slice_as(kind, items)))
}

/// A struct of type `ty` with the field values from register `start`
/// (`NewStruct`).
pub(crate) fn new_struct<C>(
    module: &Module<C>,
    regs: &[Value],
    start: Reg,
    ty: u16,
    meter: &mut Meter,
) -> Result<Value, String> {
    let Some(st) = module.struct_types.get(usize::from(ty)) else {
        return Err("internal error: invalid struct type".to_string());
    };
    let n = st.fields.len();
    let s = usize::from(start);
    meter.alloc(n * size_of::<Value>())?;
    let Some(values) = regs.get(s..s + n) else {
        return Err("internal error: field window out of range".to_string());
    };
    Ok(Value::Struct(StructValue::new(st, values)))
}

/// The enum variant of constructor `ctor` with the payload from register
/// `start` (`NewVariant`).
pub(crate) fn new_variant<C>(
    module: &Module<C>,
    regs: &[Value],
    start: Reg,
    ctor: u16,
    meter: &mut Meter,
) -> Result<Value, String> {
    let Some((ty, tag)) = module.variant_ctors.get(usize::from(ctor)) else {
        return Err("internal error: invalid enum constructor".to_string());
    };
    let n = ty.variants.get(*tag as usize).map_or(0, |v| v.fields.len());
    let s = usize::from(start);
    meter.alloc(n * size_of::<Value>())?;
    let Some(values) = regs.get(s..s + n) else {
        return Err("internal error: payload window out of range".to_string());
    };
    Ok(Value::Enum(EnumValue::new(ty, *tag, values)))
}

/// A map of the `count` key-value pairs from register `start` (`NewMap`).
pub(crate) fn new_map(
    regs: &[Value],
    start: Reg,
    count: u16,
    meter: &mut Meter,
) -> Result<Value, String> {
    let s = usize::from(start);
    let n = usize::from(count);
    meter.alloc(n * 2 * size_of::<Value>())?;
    let Some(pairs) = regs.get(s..s + 2 * n) else {
        return Err("internal error: map window out of range".to_string());
    };
    let mut map = crate::map::SparkMap::new();
    for [k, v] in pairs.as_chunks::<2>().0 {
        let Some(k) = MapKey::from_value(k) else {
            return Err(TYPE_FAULT.to_string());
        };
        map.insert(k, v.clone());
    }
    Ok(Value::Map(Rc::new(std::cell::RefCell::new(map))))
}

/// `map[key]` (`GetMap`); a missing key is an error.
#[inline]
pub(crate) fn get_map(map: &Value, key: &Value) -> Result<Value, String> {
    match (map, KeyRef::from_value(key)) {
        (Value::Map(m), Some(k)) => match m.try_borrow() {
            Ok(m) => m
                .get_ref(k)
                .cloned()
                .ok_or_else(|| builtins::missing_key(key)),
            Err(_) => Err("map is currently borrowed by the host".to_string()),
        },
        _ => Err(TYPE_FAULT.to_string()),
    }
}

/// Looks `key` up in `map` without building an owned key. `None` when the
/// operation would fault (not a map, not a valid key, map borrowed by the
/// host; [`map_fault`] says which), else the value, if the key has one.
pub(crate) fn map_lookup(map: &Value, key: &Value) -> Option<Option<Value>> {
    let Value::Map(m) = map else { return None };
    let m = m.try_borrow().ok()?;
    Some(m.lookup(key)?.cloned())
}

/// Whether `map` has `key` (`None` for a fault, as [`map_lookup`]).
pub(crate) fn map_has(map: &Value, key: &Value) -> Option<bool> {
    let Value::Map(m) = map else { return None };
    let m = m.try_borrow().ok()?;
    Some(m.lookup(key)?.is_some())
}

/// Removes `key` from `map`, returning whether it was there (`None` for a
/// fault, as [`map_lookup`]).
pub(crate) fn map_remove(map: &Value, key: &Value) -> Option<bool> {
    let (Value::Map(m), Some(k)) = (map, KeyRef::from_value(key)) else {
        return None;
    };
    let mut m = m.try_borrow_mut().ok()?;
    Some(m.remove_ref(k).is_some())
}

/// The fault of a `has`, `get` or `remove` that [`map_lookup`], [`map_has`]
/// or [`map_remove`] (`write`) refused.
#[cold]
pub(crate) fn map_fault(map: &Value, key: &Value, write: bool) -> String {
    match (map, KeyRef::from_value(key)) {
        (Value::Map(m), Some(_))
            if if write {
                m.try_borrow_mut().is_err()
            } else {
                m.try_borrow().is_err()
            } =>
        {
            builtins::borrow_err()
        }
        _ => TYPE_FAULT.to_string(),
    }
}

/// One step of `for k, v in map` (`ForMap`): registers `base` to
/// `base + 3` hold the map, the cursor (the last key, `unit` before the
/// first), the key and the value. `Ok(false)` when the loop is done.
pub(crate) fn for_map(regs: &mut [Value], base: Reg) -> Result<bool, String> {
    let s = usize::from(base);
    let next = match (regs.get(s), regs.get(s + 1)) {
        (Some(Value::Map(m)), Some(cursor)) => match m.try_borrow_mut() {
            Ok(mut m) => match cursor {
                Value::Unit => m.entry_after(None),
                cursor => KeyRef::from_value(cursor).and_then(|k| m.entry_after(Some(k))),
            },
            Err(_) => return Err("map is currently borrowed by the host".to_string()),
        },
        _ => return Err(TYPE_FAULT.to_string()),
    };
    let Some((k, v)) = next else { return Ok(false) };
    let Some([cursor, key, value]) = regs.get_mut(s + 1..s + 4) else {
        return Err("internal error: loop window out of range".to_string());
    };
    put(cursor, k.clone());
    put(key, k);
    put(value, v);
    Ok(true)
}

/// One step of `for x in array` (`ForEach`): registers `base`, `base + 1`
/// and `base + 2` hold the array, the next index and the loop variable.
/// `Ok(false)` when the loop is done.
#[inline]
pub(crate) fn for_each(regs: &mut [Value], base: Reg) -> Result<bool, String> {
    let s = usize::from(base);
    let Some([arr, idx, slot]) = regs.get_mut(s..s + 3) else {
        return Err(TYPE_FAULT.to_string());
    };
    let (Value::Array(items), Value::Int(i)) = (&*arr, &mut *idx) else {
        return Err(TYPE_FAULT.to_string());
    };
    let Ok(items) = items.try_borrow() else {
        return Err("array is currently borrowed by the host".to_string());
    };
    // The element goes straight into the loop variable (typed, in place).
    let loaded = usize::try_from(*i).is_ok_and(|k| fast::load_elem(&items, k, slot));
    if loaded {
        *i += 1;
    }
    Ok(loaded)
}

/// `arr[idx]` (`GetIndex`, `GetGlobalIndex`).
#[inline]
pub(crate) fn get_index(arr: &Value, idx: &Value) -> Result<Value, String> {
    let (Value::Array(items), Value::Int(i)) = (arr, idx) else {
        return Err(TYPE_FAULT.to_string());
    };
    let Ok(items) = items.try_borrow() else {
        return Err("array is currently borrowed by the host".to_string());
    };
    match usize::try_from(*i).ok().and_then(|k| items.get(k)) {
        Some(v) => Ok(v),
        None => Err(format!(
            "index {i} out of bounds for array of length {}",
            items.len()
        )),
    }
}

/// `arr[idx] = value` (`SetIndex`).
pub(crate) fn set_index(arr: &Value, idx: &Value, value: Value) -> Result<(), String> {
    match (arr, idx) {
        (Value::Array(items), Value::Int(i)) => match items.try_borrow_mut() {
            Ok(mut items) => {
                let len = items.len();
                // A value of another kind generalizes the storage (see
                // `Array::set`).
                match usize::try_from(*i) {
                    Ok(k) if items.set(k, value) => Ok(()),
                    _ => Err(format!("index {i} out of bounds for array of length {len}")),
                }
            }
            Err(_) => Err("array is currently borrowed by the host".to_string()),
        },
        _ => Err(TYPE_FAULT.to_string()),
    }
}

pub(crate) fn get_index_field(arr: &Value, idx: &Value, field: u8) -> Result<Value, String> {
    let (Value::Array(items), Value::Int(i)) = (arr, idx) else {
        return Err(TYPE_FAULT.to_string());
    };
    let Ok(items) = items.try_borrow() else {
        return Err("array is currently borrowed by the host".to_string());
    };
    let len = items.len();
    let Some(k) = usize::try_from(*i).ok().filter(|&k| k < len) else {
        return Err(format!("index {i} out of bounds for array of length {len}"));
    };
    // Structs and enums are always stored as values.
    let v = match items.as_values().and_then(|v| v.get(k)) {
        Some(Value::Struct(s)) => s.fields.get(usize::from(field)),
        Some(Value::Enum(e)) => e.payload.get(usize::from(field)),
        _ => None,
    };
    v.cloned().ok_or_else(|| TYPE_FAULT.to_string())
}

/// Stores `value` into field `field` of the struct held in `arr[idx]`, in
/// place. A shared struct is cloned first (copy on write); the clone is
/// charged against the allocation budget, and inside a write-back sequence
/// (`critical`) a failed charge is deferred to its end like other faults
/// there.
pub(crate) fn set_index_field(
    arr: &Value,
    idx: &Value,
    field: u8,
    value: Value,
    meter: &mut Meter,
    critical: bool,
    deferred: &mut Option<String>,
) -> Result<(), String> {
    let (Value::Array(items), Value::Int(i)) = (arr, idx) else {
        return Err(TYPE_FAULT.to_string());
    };
    let Ok(mut items) = items.try_borrow_mut() else {
        return Err("array is currently borrowed by the host".to_string());
    };
    let len = items.len();
    let Some(k) = usize::try_from(*i).ok().filter(|&k| k < len) else {
        return Err(format!("index {i} out of bounds for array of length {len}"));
    };
    let Some(Value::Struct(s)) = (match &mut *items {
        Array::Values(v) => v.get_mut(k),
        _ => None,
    }) else {
        return Err(TYPE_FAULT.to_string());
    };
    if Rc::strong_count(s) > 1
        && let Err(e) = meter.alloc(size_of_val(&s.fields))
    {
        if critical {
            deferred.get_or_insert(e);
        } else {
            return Err(e);
        }
    }
    match StructValue::make_mut(s).get_mut(usize::from(field)) {
        Some(f) => {
            put(f, value);
            Ok(())
        }
        None => Err(TYPE_FAULT.to_string()),
    }
}

/// Clears the returning frame if needed and pops the caller frame.
fn finish_frame(regs: &mut [Value], frames: &mut Vec<Frame>, f: &Function) -> Option<Frame> {
    if f.clear_on_return {
        // A `mut fn` method keeps register 0 (`this`): the caller writes it
        // back to the receiver.
        let start = usize::from(f.keep_receiver);
        let end = (f.num_regs as usize).min(regs.len());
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

fn component4(q: PackedQuat, c: u8) -> Option<f32> {
    match c {
        0 => Some(q.x),
        1 => Some(q.y),
        2 => Some(q.z),
        3 => Some(q.w),
        _ => None,
    }
}

fn set_f32(slot: &mut f32, x: f32) -> bool {
    *slot = x;
    true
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
    fn put_drops_heap_values_and_skips_plain_data() {
        let s: Rc<str> = Rc::from("x");
        let arr = Value::array(vec![Value::Int(1)]);
        let Value::Array(arr_rc) = &arr else {
            unreachable!()
        };
        let arr_rc = Rc::clone(arr_rc);
        // Overwriting a heap value releases its reference.
        let mut slot = Value::Str(Rc::clone(&s));
        assert_eq!(Rc::strong_count(&s), 2);
        put(&mut slot, Value::Float(1.0));
        assert_eq!(Rc::strong_count(&s), 1);
        assert_eq!(slot, Value::Float(1.0));
        put(&mut slot, arr);
        assert_eq!(Rc::strong_count(&arr_rc), 2);
        put(&mut slot, Value::Unit);
        assert_eq!(Rc::strong_count(&arr_rc), 1);
        // Plain data over plain data of another kind.
        put(&mut slot, Value::Int(3));
        put(&mut slot, Value::Vec3(glam::Vec3::ONE));
        assert_eq!(slot, Value::Vec3(glam::Vec3::ONE));
        // Exactly the reference-counted variants own heap objects.
        let heap = [
            Value::Str(Rc::clone(&s)),
            Value::Array(Rc::clone(&arr_rc)),
            Value::empty_map(),
        ];
        assert!(heap.iter().all(Value::owns_heap));
        let plain = [
            Value::Unit,
            Value::Bool(true),
            Value::Int(1),
            Value::Float(1.0),
            Value::Vec2(glam::Vec2::ONE),
            Value::Vec3(glam::Vec3::ONE),
            Value::from(glam::Quat::IDENTITY),
            Value::Entity(7),
        ];
        assert!(!plain.iter().any(Value::owns_heap));
    }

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
        assert_eq!(component4(PackedQuat::IDENTITY, 3), Some(1.0));
        assert_eq!(component4(PackedQuat::IDENTITY, 4), None);
        let mut a = [0.0f32; 2];
        assert!(set_component(&mut a, 1, 5.0));
        assert!(!set_component(&mut a, 2, 5.0));
        assert_eq!(a, [0.0, 5.0]);
    }
}
