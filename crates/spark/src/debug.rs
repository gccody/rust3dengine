//! Script debugging: line breakpoints, stepping, pausing on runtime errors
//! and inspection of a paused call (stack, locals, script variables, watch
//! expressions).
//!
//! # Why the VM pauses by returning
//!
//! A paused script must not block the host: an editor has to keep drawing
//! its UI (and answering automation requests) while the user looks at the
//! stack. The VM therefore never waits inside a breakpoint. When a
//! debuggable call (see [`Instance::call_hook_debuggable`]) reaches a
//! breakpoint, the interpreter saves its registers, call frames, program
//! counter and remaining budgets in the [`Vm`] and returns
//! [`CallOutcome::Paused`]. The host keeps the [`Instance`] aside, shows the
//! paused state through the inspection methods, and later continues the
//! call with [`Instance::resume`], which picks up exactly where the
//! interpreter stopped.
//!
//! # Zero cost when no debugger is attached
//!
//! The interpreter loop is compiled twice (a `const` generic): the normal
//! loop contains no line checks at all, and a second copy checks for
//! breakpoints and steps whenever execution reaches a new source line. A
//! call only runs the checking copy while a step is pending or a file its
//! module was compiled from has breakpoints, so scripts without
//! breakpoints run at full speed even while others are being debugged.
//! Pause-on-error needs no line checks: both copies hand a fault to the
//! same out-of-line function, which parks the call instead of failing it.
//!
//! [`Vm`]: crate::Vm
//! [`Instance`]: crate::Instance
//! [`Instance::call_hook_debuggable`]: crate::Instance::call_hook_debuggable
//! [`Instance::resume`]: crate::Instance::resume

use crate::value::{MapKey, Value};
use crate::vm::RuntimeError;
use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::rc::Rc;

/// Maximum number of files with breakpoints a [`Debugger`] keeps.
pub const MAX_BREAKPOINT_FILES: usize = 4096;

/// Maximum number of breakpoints per file.
pub const MAX_BREAKPOINTS_PER_FILE: usize = 4096;

/// Maximum length (characters) of a watch expression.
pub const MAX_WATCH_LEN: usize = 256;

/// Is `expr` longer than [`MAX_WATCH_LEN`] characters? (Text fields limit
/// characters, so the limit is in characters, not bytes.)
#[must_use]
pub fn watch_too_long(expr: &str) -> bool {
    expr.len() > MAX_WATCH_LEN * 4 || expr.chars().count() > MAX_WATCH_LEN
}

/// Maximum nesting depth of a [`VarNode`] tree.
pub const MAX_VAR_DEPTH: usize = 8;

/// Maximum number of children listed under one [`VarNode`] (the rest are
/// summarized by one marker child).
pub const MAX_VAR_CHILDREN: usize = 200;

/// Maximum length (bytes) of a [`VarNode::value`] summary.
pub const MAX_VALUE_TEXT: usize = 160;

/// The result of a call that may pause in the debugger.
#[derive(Clone, Debug, PartialEq)]
pub enum CallOutcome<T> {
    /// The call ran to completion.
    Done(T),
    /// The call paused; continue it with
    /// [`Instance::resume`](crate::Instance::resume).
    Paused,
}

/// How a paused call continues.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Resume {
    /// Run until the next breakpoint (or the end of the call).
    Continue,
    /// Stop at the next source line executed, entering called functions.
    StepInto,
    /// Stop at the next source line of the current function (or of its
    /// caller once it returns); calls run to completion.
    StepOver,
    /// Stop at the next source line after the current function returns.
    StepOut,
}

/// A pending step: where the interpreter stops next.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Step {
    /// Any new line (step into).
    Any,
    /// Any new line, reported as [`PauseReason::Requested`].
    Requested,
    /// A new line at call depth `<= depth` (step over).
    Over(usize),
    /// A new line at call depth `< depth` (step out).
    Out(usize),
}

/// Why a debuggable call paused.
#[derive(Clone, Debug, PartialEq)]
pub enum PauseReason {
    /// Execution reached a line with a breakpoint.
    Breakpoint,
    /// A step finished.
    Step,
    /// The host requested a pause ([`Debugger::request_pause`]).
    Requested,
    /// The call raised a runtime error (with [`Debugger::set_pause_on_error`]
    /// enabled). Resuming fails the call with this error.
    Error(RuntimeError),
}

impl fmt::Display for PauseReason {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            PauseReason::Breakpoint => f.write_str("breakpoint"),
            PauseReason::Step => f.write_str("step"),
            PauseReason::Requested => f.write_str("pause"),
            PauseReason::Error(e) => write!(f, "error: {}", e.message),
        }
    }
}

/// Errors from [`Debugger::set_breakpoints`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum BreakpointError {
    /// Too many files have breakpoints.
    TooManyFiles,
    /// Too many breakpoints in one file.
    TooManyLines(String),
    /// Line 0 (lines are 1-based).
    InvalidLine(String),
}

impl fmt::Display for BreakpointError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            BreakpointError::TooManyFiles => write!(
                f,
                "too many files with breakpoints (the limit is {MAX_BREAKPOINT_FILES})"
            ),
            BreakpointError::TooManyLines(p) => write!(
                f,
                "too many breakpoints in {p} (the limit is {MAX_BREAKPOINTS_PER_FILE})"
            ),
            BreakpointError::InvalidLine(p) => write!(f, "{p}: lines are numbered from 1"),
        }
    }
}

impl std::error::Error for BreakpointError {}

/// The debugger state attached to a [`Vm`](crate::Vm) with
/// [`Vm::set_debugger`](crate::Vm::set_debugger): breakpoints, the
/// pause-on-error switch and the pending step.
///
/// Breakpoints are keyed by the module path a function was compiled from
/// (the `path` given to [`compile`](crate::compile), or the resolved path of
/// an imported module) and a 1-based line. Execution pauses *before* the
/// first instruction of that line runs.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Debugger {
    breakpoints: BTreeMap<String, BTreeSet<u32>>,
    pause_on_error: bool,
    pub(crate) step: Option<Step>,
}

impl Debugger {
    /// A debugger without breakpoints.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Replaces the breakpoints of one file (an empty list removes them).
    ///
    /// # Errors
    /// Fails (changing nothing) for line 0 or when a limit
    /// ([`MAX_BREAKPOINT_FILES`], [`MAX_BREAKPOINTS_PER_FILE`]) is exceeded.
    pub fn set_breakpoints(
        &mut self,
        path: &str,
        lines: impl IntoIterator<Item = u32>,
    ) -> Result<(), BreakpointError> {
        let set: BTreeSet<u32> = lines.into_iter().collect();
        if set.contains(&0) {
            return Err(BreakpointError::InvalidLine(path.to_string()));
        }
        if set.len() > MAX_BREAKPOINTS_PER_FILE {
            return Err(BreakpointError::TooManyLines(path.to_string()));
        }
        if set.is_empty() {
            self.breakpoints.remove(path);
            return Ok(());
        }
        if !self.breakpoints.contains_key(path) && self.breakpoints.len() >= MAX_BREAKPOINT_FILES {
            return Err(BreakpointError::TooManyFiles);
        }
        self.breakpoints.insert(path.to_string(), set);
        Ok(())
    }

    /// Removes every breakpoint.
    pub fn clear_breakpoints(&mut self) {
        self.breakpoints.clear();
    }

    /// Every file with breakpoints and its lines, sorted by path.
    pub fn breakpoints(&self) -> impl Iterator<Item = (&str, &BTreeSet<u32>)> {
        self.breakpoints.iter().map(|(p, l)| (p.as_str(), l))
    }

    /// Is there a breakpoint at `path:line`?
    #[must_use]
    pub fn has_breakpoint(&self, path: &str, line: u32) -> bool {
        self.breakpoints
            .get(path)
            .is_some_and(|l| l.contains(&line))
    }

    /// Pause (instead of failing) when a debuggable call raises a runtime
    /// error, so the stack and locals at the fault can be inspected.
    pub fn set_pause_on_error(&mut self, on: bool) {
        self.pause_on_error = on;
    }

    /// See [`Debugger::set_pause_on_error`].
    #[must_use]
    pub fn pause_on_error(&self) -> bool {
        self.pause_on_error
    }

    /// Pauses at the next source line any debuggable call executes.
    pub fn request_pause(&mut self) {
        self.step = Some(Step::Requested);
    }

    /// Cancels a pending step or pause request.
    pub fn cancel_step(&mut self) {
        self.step = None;
    }

    /// Is a step or pause request pending?
    #[must_use]
    pub fn is_stepping(&self) -> bool {
        self.step.is_some()
    }

    /// Is anything set that can stop a debuggable call at a line
    /// (breakpoints or a pending step)? Pause-on-error needs no line checks:
    /// the normal interpreter pauses at a fault by itself.
    #[must_use]
    pub fn is_armed(&self) -> bool {
        !self.breakpoints.is_empty() || self.step.is_some()
    }

    /// Does a call of a module made of functions from `paths` need the
    /// checking interpreter (a step is pending, or one of those files has
    /// breakpoints)? Calls of other modules run at full speed even while
    /// breakpoints exist elsewhere.
    pub(crate) fn arms(&self, paths: &[Rc<str>]) -> bool {
        self.step.is_some()
            || (!self.breakpoints.is_empty()
                && paths.iter().any(|p| self.breakpoints.contains_key(&**p)))
    }

    /// The breakpoint lines of one file (looked up once per function entry
    /// by the checking interpreter, so line checks are integer lookups).
    pub(crate) fn lines_in(&self, path: &str) -> Option<&BTreeSet<u32>> {
        self.breakpoints.get(path)
    }

    /// A debuggable call finished while a step was pending: the step can no
    /// longer refer to its frames, so it stops at the next line of whatever
    /// script code runs next.
    pub(crate) fn call_finished(&mut self) {
        if matches!(self.step, Some(Step::Over(_) | Step::Out(_))) {
            self.step = Some(Step::Any);
        }
    }
}

/// Decides whether to pause on reaching a new line at call depth `depth`
/// (number of caller frames), given the pending `step` and whether the line
/// has a breakpoint. Any pause clears the pending step (the VM does that
/// when it parks the call).
pub(crate) fn line_pause(
    step: Option<Step>,
    breakpoint: bool,
    depth: usize,
) -> Option<PauseReason> {
    let step_done = match step {
        Some(Step::Any | Step::Requested) => true,
        Some(Step::Over(d)) => depth <= d,
        Some(Step::Out(d)) => depth < d,
        None => false,
    };
    if breakpoint {
        Some(PauseReason::Breakpoint)
    } else if !step_done {
        None
    } else if step == Some(Step::Requested) {
        Some(PauseReason::Requested)
    } else {
        Some(PauseReason::Step)
    }
}

/// One frame of a paused call's stack (see
/// [`Instance::paused_stack`](crate::Instance::paused_stack)).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StackFrame {
    /// Function name (`util.lerp` for imported functions, `Point.length`
    /// for methods, `<init NAME>` for global initializers).
    pub function: String,
    /// Path of the module the function was compiled from.
    pub path: String,
    /// 1-based line of the frame's current instruction.
    pub line: u32,
    /// 1-based column of the frame's current instruction.
    pub col: u32,
}

impl fmt::Display for StackFrame {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "at {} ({}:{}:{})",
            self.function, self.path, self.line, self.col
        )
    }
}

/// A named value visible in a paused frame.
#[derive(Clone, Debug, PartialEq)]
pub struct Variable {
    /// Variable name (`this` in methods, `self` for the entity).
    pub name: String,
    /// Declared type (or the value's kind when the type is unknown).
    pub ty: String,
    /// Current value (shares storage with the script: do not mutate arrays
    /// or maps through it).
    pub value: Value,
}

impl Variable {
    /// The variable as an expandable tree.
    #[must_use]
    pub fn tree(&self) -> VarNode {
        VarNode::build(&self.name, Some(&self.ty), &self.value)
    }
}

/// A value rendered as a tree for display: structs, enums, arrays, maps and
/// vectors have children. Sizes are bounded ([`MAX_VAR_DEPTH`],
/// [`MAX_VAR_CHILDREN`], [`MAX_VALUE_TEXT`]), so huge values stay cheap.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct VarNode {
    /// Name, field name or `[index]`.
    pub name: String,
    /// Type or kind.
    pub ty: String,
    /// Short one-line rendering of the value.
    pub value: String,
    /// Nested values.
    pub children: Vec<VarNode>,
}

impl VarNode {
    /// Renders `value` (named `name`; `ty` overrides the kind shown).
    #[must_use]
    pub fn build(name: &str, ty: Option<&str>, value: &Value) -> VarNode {
        let mut budget = 4096usize;
        Self::node(name, ty, value, 0, &mut budget)
    }

    fn node(
        name: &str,
        ty: Option<&str>,
        value: &Value,
        depth: usize,
        budget: &mut usize,
    ) -> VarNode {
        *budget = budget.saturating_sub(1);
        let ty = ty.map_or_else(|| kind_of(value), str::to_string);
        let mut node = VarNode {
            name: name.to_string(),
            ty,
            value: summary(value),
            children: Vec::new(),
        };
        if depth >= MAX_VAR_DEPTH {
            return node;
        }
        let push = |node: &mut VarNode, name: String, v: &Value, budget: &mut usize| {
            node.children
                .push(Self::node(&name, None, v, depth + 1, budget));
        };
        match value {
            Value::Vec2(v) => {
                for (n, x) in [("x", v.x), ("y", v.y)] {
                    push(
                        &mut node,
                        n.to_string(),
                        &Value::Float(f64::from(x)),
                        budget,
                    );
                }
            }
            Value::Vec3(v) => {
                for (n, x) in [("x", v.x), ("y", v.y), ("z", v.z)] {
                    push(
                        &mut node,
                        n.to_string(),
                        &Value::Float(f64::from(x)),
                        budget,
                    );
                }
            }
            Value::Quat(q) => {
                for (n, x) in [("x", q.x), ("y", q.y), ("z", q.z), ("w", q.w)] {
                    push(
                        &mut node,
                        n.to_string(),
                        &Value::Float(f64::from(x)),
                        budget,
                    );
                }
            }
            Value::Struct(s) => {
                for (f, v) in s.ty.fields.iter().zip(s.fields.iter()) {
                    if *budget == 0 {
                        break;
                    }
                    let child = Self::node(&f.name, Some(&f.ty.to_string()), v, depth + 1, budget);
                    node.children.push(child);
                }
            }
            Value::Enum(e) => {
                let types =
                    e.ty.variants
                        .get(e.tag as usize)
                        .map(|v| v.fields.clone())
                        .unwrap_or_default();
                for (i, v) in e.payload.iter().enumerate() {
                    if *budget == 0 {
                        break;
                    }
                    let ty = types.get(i).map(ToString::to_string);
                    node.children.push(Self::node(
                        &i.to_string(),
                        ty.as_deref(),
                        v,
                        depth + 1,
                        budget,
                    ));
                }
            }
            Value::Array(items) => {
                if let Ok(items) = items.try_borrow() {
                    for (i, v) in items.iter().enumerate() {
                        if i >= MAX_VAR_CHILDREN || *budget == 0 {
                            node.children.push(more(items.len() - i));
                            break;
                        }
                        push(&mut node, format!("[{i}]"), v, budget);
                    }
                }
            }
            Value::Map(map) => {
                if let Ok(map) = map.try_borrow() {
                    for (i, (k, v)) in map.iter().enumerate() {
                        if i >= MAX_VAR_CHILDREN || *budget == 0 {
                            node.children.push(more(map.len() - i));
                            break;
                        }
                        let key = match k {
                            MapKey::Str(s) => format!("[{:?}]", &**s),
                            other => format!("[{}]", other.to_value()),
                        };
                        push(&mut node, key, v, budget);
                    }
                }
            }
            _ => {}
        }
        node
    }

    /// Number of nodes in the tree (this one included).
    #[must_use]
    pub fn count(&self) -> usize {
        1 + self.children.iter().map(VarNode::count).sum::<usize>()
    }
}

fn more(n: usize) -> VarNode {
    VarNode {
        name: "…".to_string(),
        ty: String::new(),
        value: format!("{n} more"),
        children: Vec::new(),
    }
}

/// The kind of a value with the struct/enum name (`Point`, `[int]`...).
fn kind_of(v: &Value) -> String {
    match v {
        Value::Struct(s) => s.ty.name.clone(),
        Value::Enum(e) => e.ty.name.clone(),
        Value::Array(a) => match a.try_borrow() {
            Ok(items) => format!("array ({} items)", items.len()),
            Err(_) => "array".to_string(),
        },
        Value::Map(m) => match m.try_borrow() {
            Ok(map) => format!("map ({} entries)", map.len()),
            Err(_) => "map".to_string(),
        },
        other => other.kind_name().to_string(),
    }
}

/// One-line rendering of a value, at most [`MAX_VALUE_TEXT`] bytes.
#[must_use]
pub fn summary(v: &Value) -> String {
    let mut out = String::new();
    let complete = match v {
        Value::Str(s) => {
            let quoted = format!("{:?}", &**s);
            if quoted.len() <= MAX_VALUE_TEXT {
                out = quoted;
                true
            } else {
                out = quoted;
                false
            }
        }
        Value::Enum(e) => {
            out.push_str(&e.ty.name);
            out.push('.');
            out.push_str(e.variant());
            if e.payload.is_empty() {
                true
            } else {
                out.push('(');
                let mut ok = true;
                for (i, p) in e.payload.iter().enumerate() {
                    if i > 0 {
                        out.push_str(", ");
                    }
                    if !p.write_bounded(&mut out, MAX_VALUE_TEXT) {
                        ok = false;
                        break;
                    }
                }
                if ok {
                    out.push(')');
                }
                ok && out.len() <= MAX_VALUE_TEXT
            }
        }
        other => other.write_bounded(&mut out, MAX_VALUE_TEXT),
    };
    if !complete {
        let mut cut = out.len().min(MAX_VALUE_TEXT.saturating_sub(3));
        while !out.is_char_boundary(cut) {
            cut -= 1;
        }
        out.truncate(cut);
        out.push('…');
    }
    out
}

/// Evaluates a watch expression: a variable followed by any number of
/// `.field`, `.x`/`.y`/`.z`/`.w`, `.len` and `[index]` accessors, where an
/// index is an integer, a string or boolean literal, or another watch
/// expression (`enemies[i].hp`, `scores["bob"]`, `pos.y`, `items.len`).
///
/// Watch expressions never call functions and cannot change state. `lookup`
/// resolves a root variable name.
///
/// # Errors
/// Returns a message for syntax errors, unknown names, missing fields or
/// keys and out-of-range indices.
pub fn eval_watch(expr: &str, lookup: &dyn Fn(&str) -> Option<Value>) -> Result<Value, String> {
    if watch_too_long(expr) {
        return Err(format!(
            "watch expression too long (the limit is {MAX_WATCH_LEN} characters)"
        ));
    }
    let mut p = WatchParser {
        src: expr.as_bytes(),
        text: expr,
        pos: 0,
        lookup,
        depth: 0,
    };
    p.skip_ws();
    if p.pos >= p.src.len() {
        return Err("empty watch expression".to_string());
    }
    let v = p.path()?;
    p.skip_ws();
    if p.pos < p.src.len() {
        return Err(format!(
            "unexpected `{}` at column {}",
            expr[p.pos..]
                .chars()
                .next()
                .map(String::from)
                .unwrap_or_default(),
            p.pos + 1
        ));
    }
    Ok(v)
}

struct WatchParser<'a> {
    src: &'a [u8],
    text: &'a str,
    pos: usize,
    lookup: &'a dyn Fn(&str) -> Option<Value>,
    depth: u32,
}

impl WatchParser<'_> {
    fn skip_ws(&mut self) {
        while self.src.get(self.pos).is_some_and(u8::is_ascii_whitespace) {
            self.pos += 1;
        }
    }

    fn ident(&mut self) -> Option<String> {
        let start = self.pos;
        while self
            .src
            .get(self.pos)
            .is_some_and(|c| c.is_ascii_alphanumeric() || *c == b'_')
        {
            self.pos += 1;
        }
        let word = &self.text[start..self.pos];
        let first_ok = word
            .as_bytes()
            .first()
            .is_some_and(|c| c.is_ascii_alphabetic() || *c == b'_');
        if first_ok {
            Some(word.to_string())
        } else {
            self.pos = start;
            None
        }
    }

    fn digits(&mut self) -> Option<String> {
        let start = self.pos;
        while self.src.get(self.pos).is_some_and(u8::is_ascii_digit) {
            self.pos += 1;
        }
        (self.pos > start).then(|| self.text[start..self.pos].to_string())
    }

    fn path(&mut self) -> Result<Value, String> {
        self.depth += 1;
        if self.depth > 16 {
            return Err("watch expression nested too deeply".to_string());
        }
        let at = self.pos + 1;
        let name = self
            .ident()
            .ok_or_else(|| format!("expected a variable name at column {at}"))?;
        let mut v = (self.lookup)(&name).ok_or_else(|| format!("no variable named `{name}`"))?;
        let mut shown = name;
        loop {
            self.skip_ws();
            match self.src.get(self.pos) {
                Some(b'.') => {
                    self.pos += 1;
                    self.skip_ws();
                    let at = self.pos + 1;
                    let field = match self.ident() {
                        Some(f) => f,
                        // Enum payload index: `.0`.
                        None => self
                            .digits()
                            .ok_or_else(|| format!("expected a field name at column {at}"))?,
                    };
                    v = member(&v, &field).ok_or_else(|| {
                        format!("`{shown}` ({}) has no member `{field}`", kind_of(&v))
                    })?;
                    shown = format!("{shown}.{field}");
                }
                Some(b'[') => {
                    self.pos += 1;
                    self.skip_ws();
                    let key = self.index_value()?;
                    self.skip_ws();
                    if self.src.get(self.pos) != Some(&b']') {
                        return Err(format!("expected `]` at column {}", self.pos + 1));
                    }
                    self.pos += 1;
                    v = index(&v, &key).map_err(|e| format!("`{shown}`: {e}"))?;
                    shown = format!("{shown}[{}]", summary(&key));
                }
                _ => break,
            }
        }
        self.depth -= 1;
        Ok(v)
    }

    fn index_value(&mut self) -> Result<Value, String> {
        match self.src.get(self.pos) {
            Some(b'"') => {
                self.pos += 1;
                let mut s = String::new();
                loop {
                    let Some(&c) = self.src.get(self.pos) else {
                        return Err("unterminated string".to_string());
                    };
                    match c {
                        b'"' => {
                            self.pos += 1;
                            return Ok(Value::str(&s));
                        }
                        b'\\' => {
                            let esc = self.src.get(self.pos + 1).copied();
                            s.push(match esc {
                                Some(b'n') => '\n',
                                Some(b't') => '\t',
                                Some(b'"') => '"',
                                Some(b'\\') => '\\',
                                _ => return Err("invalid escape in string".to_string()),
                            });
                            self.pos += 2;
                        }
                        _ => {
                            let ch = self.text[self.pos..].chars().next().unwrap_or('?');
                            s.push(ch);
                            self.pos += ch.len_utf8();
                        }
                    }
                }
            }
            Some(c) if c.is_ascii_digit() || *c == b'-' => {
                let start = self.pos;
                self.pos += 1;
                while self.src.get(self.pos).is_some_and(u8::is_ascii_digit) {
                    self.pos += 1;
                }
                self.text[start..self.pos]
                    .parse::<i64>()
                    .map(Value::Int)
                    .map_err(|_| format!("invalid index `{}`", &self.text[start..self.pos]))
            }
            _ => {
                let save = self.pos;
                if let Some(word) = self.ident() {
                    match word.as_str() {
                        "true" => return Ok(Value::Bool(true)),
                        "false" => return Ok(Value::Bool(false)),
                        _ => self.pos = save,
                    }
                }
                self.path()
            }
        }
    }
}

/// `v.name`: struct field, vector component, enum payload index or `len`.
fn member(v: &Value, name: &str) -> Option<Value> {
    let comp = |c: f32| Some(Value::Float(f64::from(c)));
    match (v, name) {
        (Value::Vec2(v), "x") => comp(v.x),
        (Value::Vec2(v), "y") => comp(v.y),
        (Value::Vec3(v), "x") => comp(v.x),
        (Value::Vec3(v), "y") => comp(v.y),
        (Value::Vec3(v), "z") => comp(v.z),
        (Value::Quat(q), "x") => comp(q.x),
        (Value::Quat(q), "y") => comp(q.y),
        (Value::Quat(q), "z") => comp(q.z),
        (Value::Quat(q), "w") => comp(q.w),
        (Value::Struct(s), f) => s.field(f).cloned(),
        (Value::Enum(e), f) => f
            .parse::<usize>()
            .ok()
            .and_then(|i| e.payload.get(i).cloned()),
        (Value::Array(a), "len") => {
            Some(Value::Int(i64::try_from(a.try_borrow().ok()?.len()).ok()?))
        }
        (Value::Map(m), "len") => Some(Value::Int(i64::try_from(m.try_borrow().ok()?.len()).ok()?)),
        // Characters, like the script's `len()`.
        (Value::Str(s), "len") => Some(Value::Int(i64::try_from(s.chars().count()).ok()?)),
        _ => None,
    }
}

/// `v[key]` for arrays (int index) and maps.
fn index(v: &Value, key: &Value) -> Result<Value, String> {
    match v {
        Value::Array(a) => {
            let Value::Int(i) = key else {
                return Err(format!(
                    "array index must be an int, not {}",
                    key.kind_name()
                ));
            };
            let items = a.try_borrow().map_err(|_| "array is in use".to_string())?;
            usize::try_from(*i)
                .ok()
                .and_then(|i| items.get(i).cloned())
                .ok_or_else(|| format!("index {i} out of range (length {})", items.len()))
        }
        Value::Map(m) => {
            let k = MapKey::from_value(key)
                .ok_or_else(|| format!("a {} cannot be a map key", key.kind_name()))?;
            let map = m.try_borrow().map_err(|_| "map is in use".to_string())?;
            map.get(&k)
                .cloned()
                .ok_or_else(|| format!("no key {}", summary(key)))
        }
        other => Err(format!("cannot index a {}", kind_of(other))),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn breakpoints_are_validated_and_replaced_per_file() {
        let mut d = Debugger::new();
        assert!(!d.is_armed());
        d.set_pause_on_error(true);
        assert!(!d.is_armed(), "pause on error needs no line checks");
        d.set_pause_on_error(false);
        d.set_breakpoints("a.spk", [3, 1, 3]).unwrap();
        assert!(d.is_armed());
        assert!(d.arms(&[Rc::from("b.spk"), Rc::from("a.spk")]));
        assert!(!d.arms(&[Rc::from("b.spk")]), "other files run fast");
        assert_eq!(d.lines_in("a.spk").map(BTreeSet::len), Some(2));
        assert!(d.has_breakpoint("a.spk", 1));
        assert!(!d.has_breakpoint("a.spk", 2));
        assert_eq!(
            d.set_breakpoints("a.spk", [0]),
            Err(BreakpointError::InvalidLine("a.spk".into()))
        );
        assert!(
            d.has_breakpoint("a.spk", 3),
            "a failed update changes nothing"
        );
        d.set_breakpoints("a.spk", []).unwrap();
        assert!(!d.is_armed());
        let too_many = 1..=(MAX_BREAKPOINTS_PER_FILE as u32 + 1);
        assert!(matches!(
            d.set_breakpoints("a.spk", too_many),
            Err(BreakpointError::TooManyLines(_))
        ));
    }

    #[test]
    fn steps_fire_by_depth() {
        let over = Some(Step::Over(1));
        assert_eq!(line_pause(over, false, 2), None);
        assert_eq!(line_pause(over, false, 1), Some(PauseReason::Step));
        let out = Some(Step::Out(1));
        assert_eq!(line_pause(out, false, 1), None);
        assert_eq!(line_pause(out, false, 0), Some(PauseReason::Step));
        assert_eq!(
            line_pause(Some(Step::Requested), true, 9),
            Some(PauseReason::Breakpoint)
        );
        assert_eq!(
            line_pause(Some(Step::Requested), false, 9),
            Some(PauseReason::Requested)
        );
        assert_eq!(line_pause(None, true, 0), Some(PauseReason::Breakpoint));
        assert_eq!(line_pause(None, false, 0), None);
        let mut d = Debugger::new();
        d.step = Some(Step::Over(0));
        d.call_finished();
        assert_eq!(d.step, Some(Step::Any));
    }

    #[test]
    fn watch_paths() {
        let arr = Value::array(vec![Value::Int(10), Value::Int(20)]);
        let map = Value::map([(Value::str("bob"), Value::Float(1.5))]);
        let lookup = move |n: &str| match n {
            "arr" => Some(arr.clone()),
            "map" => Some(map.clone()),
            "i" => Some(Value::Int(1)),
            "p" => Some(Value::Vec3(glam::Vec3::new(1.0, 2.0, 3.0))),
            "name" => Some(Value::str("héllo")),
            _ => None,
        };
        assert_eq!(eval_watch("arr[i]", &lookup), Ok(Value::Int(20)));
        assert_eq!(eval_watch(" arr [ 0 ] ", &lookup), Ok(Value::Int(10)));
        assert_eq!(eval_watch("arr.len", &lookup), Ok(Value::Int(2)));
        assert_eq!(
            eval_watch("name.len", &lookup),
            Ok(Value::Int(5)),
            "characters"
        );
        assert_eq!(eval_watch("map[\"bob\"]", &lookup), Ok(Value::Float(1.5)));
        assert_eq!(eval_watch("p.y", &lookup), Ok(Value::Float(2.0)));
        assert!(
            eval_watch("arr[5]", &lookup)
                .unwrap_err()
                .contains("out of range")
        );
        assert!(
            eval_watch("nope", &lookup)
                .unwrap_err()
                .contains("no variable")
        );
        assert!(
            eval_watch("p.q", &lookup)
                .unwrap_err()
                .contains("no member")
        );
        assert!(eval_watch("arr[", &lookup).is_err());
        assert!(eval_watch("arr)", &lookup).is_err());
        assert!(eval_watch("", &lookup).is_err());
        assert!(eval_watch("map[\"x", &lookup).is_err());
        assert!(eval_watch(&"a".repeat(MAX_WATCH_LEN + 1), &lookup).is_err());
        // The limit counts characters.
        assert!(!watch_too_long(&"é".repeat(MAX_WATCH_LEN)));
        assert!(watch_too_long(&"é".repeat(MAX_WATCH_LEN + 1)));
        let deep = format!("{}i{}", "arr[".repeat(40), "]".repeat(40));
        assert!(eval_watch(&deep, &lookup).is_err());
    }

    #[test]
    fn trees_are_bounded() {
        let big = Value::array((0..1000).map(Value::Int).collect());
        let t = VarNode::build("big", None, &big);
        assert_eq!(t.children.len(), MAX_VAR_CHILDREN + 1);
        assert_eq!(t.children.last().unwrap().value, "800 more");
        assert!(t.value.len() <= MAX_VALUE_TEXT + 3);
        let long = Value::str(&"x".repeat(10_000));
        assert!(summary(&long).len() <= MAX_VALUE_TEXT + 3);
        let v = VarNode::build("v", Some("vec2"), &Value::Vec2(glam::Vec2::new(1.0, 2.0)));
        assert_eq!(v.ty, "vec2");
        assert_eq!(v.children[1].name, "y");
        assert_eq!(v.children[1].value, "2.0");
    }
}
