//! The script debugger of a running game: breakpoints, pausing a hook in
//! the middle of its execution, stepping and inspecting the paused call.
//!
//! The Spark VM pauses by *returning* (see [`spark::debug`]): a hook that
//! reaches a breakpoint comes back as paused and its [`spark::Instance`] is
//! parked here instead of going back into its slot. The simulation stops its
//! frame right there (see `simulation::flow`) and the host — the editor —
//! keeps running its UI, reading the paused stack and locals through
//! [`ScriptRuntime::pause_info`] and [`ScriptRuntime::debug_scopes`]. When
//! the user continues or steps, [`ScriptRuntime::resume`] runs the parked
//! call on, and the frame continues once it completes.
//!
//! Breakpoints can carry a [`BreakpointRule`]: a condition, a hit count or
//! a log message (a logpoint). The VM always stops at the breakpoint; the
//! rule is checked right here, against the paused frame, and when it says
//! "do not stop" the call goes on with [`Resume::Skip`], which keeps a step
//! that was in progress (stepping over a call whose breakpoint's condition
//! is false still ends on the next line).
//!
//! A function a paused hook called through a script handle runs on its
//! own VM (see `signals`), so a stop inside it is two paused calls: the
//! called function's, kept in `GameState::nested_paused` (handle calls
//! inside handle calls add more), and the hook's, waiting at the handle
//! call for its result. The stack, locals and watches combine every level
//! (innermost first); resuming drives the innermost call, and when it
//! finishes its result goes to the call waiting for it, with the same
//! step, so Step Out (or stepping past the end) stops at the calling line.
//! Abandoning the pause abandons every level.
//!
//! Only hooks dispatched by the simulation's frame can pause. Global
//! initializers, hot-reload migrations and calls made while a call is
//! already paused (an editor action that destroys an entity, say) always
//! run to completion; breakpoints in them are not hit.
//!
//! A paused call belongs to one entity's script instance. When that
//! instance goes away while it is paused (the entity is destroyed, the
//! scene is replaced, the slot gets another script), the call is
//! *abandoned*: the rest of it never runs, and the parked instance only
//! goes back into its slot if the slot still waits for it. Without that
//! check a parked instance could land in an entity of a new scene that
//! reuses the id.

use std::collections::{BTreeMap, HashMap};
use std::time::{Duration, Instant};

use ember_core::EntityId;
use serde::{Deserialize, Serialize};
use spark::{
    CallOutcome, Debugger, Delivery, Instance, Message, PauseReason, Resume, Value, VarNode,
    Variable,
};

use super::{Hook, ScriptRuntime};
use crate::state::GameState;

/// A hook call parked while it is paused in the debugger. Its instance is
/// kept in `GameState::parked`.
pub(crate) struct PausedCall {
    /// Entity whose script paused.
    id: EntityId,
    /// The script's slot ([`crate::state::InstanceSlot::serial`]).
    serial: u64,
    /// Script path.
    path: String,
    /// Time spent running the call so far (pauses excluded).
    elapsed: Duration,
}

/// Whether a dispatched hook finished or paused in the debugger.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Flow {
    /// The hook ran to completion (or the entity had nothing to run).
    Done,
    /// The hook paused; the frame must stop until it is resumed.
    Paused,
}

/// Longest logpoint message (bytes).
pub const MAX_LOG_MESSAGE: usize = 1000;

/// When a breakpoint with a hit count stops, counting the times it was
/// reached with its condition true (since the game started or its rule
/// last changed).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum HitCount {
    /// Only on hit `n`.
    Equals(u64),
    /// On hit `n` and every hit after it.
    AtLeast(u64),
    /// On every `n`-th hit.
    Every(u64),
}

impl HitCount {
    /// Does hit number `hits` (1-based) stop?
    #[must_use]
    pub fn stops(self, hits: u64) -> bool {
        match self {
            HitCount::Equals(n) => hits == n,
            HitCount::AtLeast(n) => hits >= n,
            HitCount::Every(n) => n > 0 && hits.is_multiple_of(n),
        }
    }

    /// The count `n`.
    #[must_use]
    pub fn n(self) -> u64 {
        match self {
            HitCount::Equals(n) | HitCount::AtLeast(n) | HitCount::Every(n) => n,
        }
    }
}

/// What a breakpoint does besides stopping: stop only when a condition
/// holds, only on some hits, or log a message instead of stopping.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct BreakpointRule {
    /// A Spark expression (watch syntax) evaluated in the paused frame:
    /// the breakpoint stops only when it is `true`. An expression that
    /// fails, or is not a `bool`, stops with a warning saying why.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub condition: Option<String>,
    /// Stop only on some hits (counted while the condition holds).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub hit_count: Option<HitCount>,
    /// A logpoint: log this message (each `{expression}` replaced by its
    /// value, `{{`/`}}` for braces) and go on instead of stopping.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub log: Option<String>,
}

impl BreakpointRule {
    /// A rule that changes nothing (blank texts count as unset).
    #[must_use]
    pub fn is_plain(&self) -> bool {
        self.normalized() == BreakpointRule::default()
    }

    /// The rule with blank texts removed and the others trimmed.
    #[must_use]
    pub fn normalized(&self) -> BreakpointRule {
        let text = |t: &Option<String>| {
            t.as_deref()
                .map(str::trim)
                .filter(|t| !t.is_empty())
                .map(str::to_string)
        };
        BreakpointRule {
            condition: text(&self.condition),
            hit_count: self.hit_count,
            log: text(&self.log),
        }
    }

    /// Checks sizes and counts.
    ///
    /// # Errors
    /// An over-long condition or message, or a hit count of 0.
    pub fn validate(&self) -> Result<(), String> {
        if let Some(c) = &self.condition
            && spark::debug::watch_too_long(c)
        {
            return Err(format!(
                "breakpoint condition too long (the limit is {} characters)",
                spark::debug::MAX_WATCH_LEN
            ));
        }
        if self.log.as_ref().is_some_and(|m| m.len() > MAX_LOG_MESSAGE) {
            return Err(format!(
                "log message too long (the limit is {MAX_LOG_MESSAGE} bytes)"
            ));
        }
        if self.hit_count.is_some_and(|h| h.n() == 0) {
            return Err("a hit count must be at least 1".into());
        }
        Ok(())
    }

    /// One line describing the rule (`when hp < 0 · on hit 3 · logs
    /// "hp {hp}"`), empty for a plain breakpoint.
    #[must_use]
    pub fn describe(&self) -> String {
        let mut parts = Vec::new();
        if let Some(c) = &self.condition {
            parts.push(format!("when {c}"));
        }
        match self.hit_count {
            Some(HitCount::Equals(n)) => parts.push(format!("on hit {n}")),
            Some(HitCount::AtLeast(n)) => parts.push(format!("from hit {n} on")),
            Some(HitCount::Every(n)) => parts.push(format!("every {n} hits")),
            None => {}
        }
        if let Some(m) = &self.log {
            parts.push(format!("logs \"{m}\""));
        }
        parts.join(" · ")
    }
}

/// Breakpoint rules of a running game and their hit counters.
#[derive(Debug, Default)]
pub(crate) struct Rules {
    by_path: HashMap<String, BTreeMap<u32, BreakpointRule>>,
    hits: HashMap<(String, u32), u64>,
}

/// Splits a logpoint message into text and `{expression}` parts
/// (`{{` and `}}` are literal braces; an unclosed `{` is text).
fn log_parts(msg: &str) -> Vec<(bool, String)> {
    let mut out: Vec<(bool, String)> = Vec::new();
    let mut text = String::new();
    let mut chars = msg.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '{' if chars.peek() == Some(&'{') => {
                chars.next();
                text.push('{');
            }
            '}' if chars.peek() == Some(&'}') => {
                chars.next();
                text.push('}');
            }
            '{' => {
                let mut expr = String::new();
                let mut closed = false;
                for c in chars.by_ref() {
                    if c == '}' {
                        closed = true;
                        break;
                    }
                    expr.push(c);
                }
                if closed {
                    out.push((false, std::mem::take(&mut text)));
                    out.push((true, expr));
                } else {
                    text.push('{');
                    text.push_str(&expr);
                }
            }
            c => text.push(c),
        }
    }
    out.push((false, text));
    out.retain(|(e, t)| *e || !t.is_empty());
    out
}

/// A value as a logpoint shows it: strings as they are, everything else
/// like the debugger's value column.
fn log_text(v: &Value) -> String {
    match v {
        Value::Str(s) => s.to_string(),
        other => spark::debug::summary(other),
    }
}

/// One frame of the paused call's stack.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct DebugFrame {
    /// Function name (`util.lerp` for imported functions, `Type.method` for
    /// methods).
    pub function: String,
    /// Script the function is in.
    pub path: String,
    /// 1-based line.
    pub line: u32,
    /// 1-based column.
    pub col: u32,
}

/// The paused call, as a debugger shows it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct DebugPause {
    /// Entity whose script paused.
    pub entity: u64,
    /// That entity's name.
    pub entity_name: String,
    /// The entity's script.
    pub script: String,
    /// `breakpoint`, `step`, `pause` or `error`.
    pub reason: String,
    /// For `error`: the runtime error (one line).
    pub error: Option<String>,
    /// The call stack, innermost frame first.
    pub frames: Vec<DebugFrame>,
    /// When the paused call is a function connected to a signal or a
    /// message handler: where the signal was emitted or the message sent
    /// (both are delivered after the sending call returns, so the sender
    /// is not on the stack itself).
    pub origin: Option<DebugOrigin>,
}

/// What called the paused function from elsewhere (see [`DebugOrigin`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum OriginKind {
    /// A signal it is connected to.
    Signal,
    /// A message its `on_message` handles.
    Message,
}

/// Where the signal that called a connected function was emitted, or the
/// message an `on_message` handler received was sent.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct DebugOrigin {
    /// Signal or message.
    pub kind: OriginKind,
    /// The signal's name, or the message's type (`combat.Hit`).
    pub name: String,
    /// The emitting or sending entity.
    pub source: u64,
    /// Its name when it emitted or sent.
    pub source_name: String,
    /// The script declaring the signal, or the sending script.
    pub script: String,
    /// The sending code's stack at the emit or send, innermost first. It
    /// is recorded while the debugger is armed (breakpoints set or a step
    /// pending); empty for code that ran before.
    pub frames: Vec<DebugFrame>,
}

impl DebugOrigin {
    /// "signal `opened` emitted" or "message `combat.Hit` sent".
    pub fn describe(&self) -> String {
        match self.kind {
            OriginKind::Signal => format!("signal `{}` emitted", self.name),
            OriginKind::Message => format!("message `{}` sent", self.name),
        }
    }
}

impl DebugPause {
    /// The stack as copyable text: the reason, then one `at function
    /// (path:line:col)` line per frame.
    #[must_use]
    pub fn stack_text(&self) -> String {
        let mut out = match &self.error {
            Some(e) => format!(
                "Paused on error in entity {} ({}): {e}\n",
                self.entity, self.entity_name
            ),
            None => format!(
                "Paused ({}) in entity {} ({})\n",
                self.reason, self.entity, self.entity_name
            ),
        };
        for f in &self.frames {
            out.push_str(&format!(
                "    at {} ({}:{}:{})\n",
                f.function, f.path, f.line, f.col
            ));
        }
        if let Some(o) = &self.origin {
            out.push_str(&format!(
                "  called by {} by entity {} ({}):\n",
                o.describe(),
                o.source,
                o.source_name
            ));
            for f in &o.frames {
                if f.function.is_empty() {
                    out.push_str(&format!("    at {}:{}:{}\n", f.path, f.line, f.col));
                } else {
                    out.push_str(&format!(
                        "    at {} ({}:{}:{})\n",
                        f.function, f.path, f.line, f.col
                    ));
                }
            }
        }
        out
    }
}

/// A variable as an expandable tree (bounded in size, see
/// [`spark::VarNode`]).
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize)]
pub struct DebugVar {
    /// Name, field name or `[index]`.
    pub name: String,
    /// Type.
    pub ty: String,
    /// One-line value.
    pub value: String,
    /// Fields, elements or components.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub children: Vec<DebugVar>,
}

impl From<VarNode> for DebugVar {
    fn from(n: VarNode) -> Self {
        Self {
            name: n.name,
            ty: n.ty,
            value: n.value,
            children: n.children.into_iter().map(DebugVar::from).collect(),
        }
    }
}

impl From<&Variable> for DebugVar {
    fn from(v: &Variable) -> Self {
        v.tree().into()
    }
}

/// The variables visible in one frame of the paused call.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize)]
pub struct DebugScopes {
    /// Frame index (0 = innermost).
    pub frame: usize,
    /// Parameters and locals in scope, in declaration order.
    pub locals: Vec<DebugVar>,
    /// `self` and the script's variables.
    pub globals: Vec<DebugVar>,
}

impl ScriptRuntime {
    /// Attaches or detaches the debugger. Detaching keeps nothing: the
    /// breakpoints are dropped and a paused call keeps waiting for
    /// [`ScriptRuntime::resume`].
    pub fn set_debugging(&mut self, on: bool) {
        if on {
            if self.vm.debugger().is_none() {
                self.vm.set_debugger(Some(Debugger::new()));
            }
        } else {
            self.vm.set_debugger(None);
        }
    }

    /// Is the debugger attached?
    pub fn is_debugging(&self) -> bool {
        self.vm.debugger().is_some()
    }

    /// Replaces the breakpoints of one script (attaching the debugger).
    ///
    /// # Errors
    /// Fails for line 0 or too many breakpoints.
    pub fn set_breakpoints(&mut self, path: &str, lines: &[u32]) -> Result<(), String> {
        self.set_debugging(true);
        match self.vm.debugger_mut() {
            Some(d) => d
                .set_breakpoints(path, lines.iter().copied())
                .map_err(|e| e.to_string()),
            None => Err("the debugger is not attached".into()),
        }
    }

    /// Every breakpoint, by script path.
    pub fn breakpoints(&self) -> BTreeMap<String, Vec<u32>> {
        self.vm
            .debugger()
            .map(|d| {
                d.breakpoints()
                    .map(|(p, l)| (p.to_string(), l.iter().copied().collect()))
                    .collect()
            })
            .unwrap_or_default()
    }

    /// Replaces the [`BreakpointRule`]s of one script, by line (plain rules
    /// are dropped). Its hit counters start again from zero. A rule only
    /// acts on a line that also has a breakpoint.
    ///
    /// # Errors
    /// An invalid rule (see [`BreakpointRule::validate`]); nothing changes.
    pub fn set_breakpoint_rules(
        &mut self,
        path: &str,
        rules: &BTreeMap<u32, BreakpointRule>,
    ) -> Result<(), String> {
        let mut clean = BTreeMap::new();
        for (&line, rule) in rules {
            let rule = rule.normalized();
            rule.validate().map_err(|e| format!("{path}:{line}: {e}"))?;
            if rule != BreakpointRule::default() {
                clean.insert(line, rule);
            }
        }
        self.rules.hits.retain(|(p, _), _| p != path);
        if clean.is_empty() {
            self.rules.by_path.remove(path);
        } else {
            self.rules.by_path.insert(path.to_string(), clean);
        }
        Ok(())
    }

    /// Pause (instead of only logging) when a hook raises a runtime error.
    pub fn set_pause_on_error(&mut self, on: bool) {
        self.set_debugging(true);
        if let Some(d) = self.vm.debugger_mut() {
            d.set_pause_on_error(on);
        }
    }

    /// See [`ScriptRuntime::set_pause_on_error`].
    pub fn pause_on_error(&self) -> bool {
        self.vm.debugger().is_some_and(Debugger::pause_on_error)
    }

    /// Pauses at the next script line any hook executes.
    pub fn request_pause(&mut self) {
        self.set_debugging(true);
        if let Some(d) = self.vm.debugger_mut() {
            d.request_pause();
        }
    }

    /// A step outlived the connected function or message handler it was
    /// made in, and the next code to run is not another receiver of the
    /// same emission or message: the sender has returned already (signals
    /// and messages are delivered after it), so there is no caller to
    /// return to. The step ends like a step out of a hook, instead of
    /// stopping in unrelated code. A pause request stays. Returns whether
    /// a step was ended.
    pub(crate) fn end_step_after_delivery(&mut self) -> bool {
        match self.vm.debugger_mut() {
            Some(d) if d.is_line_step() => {
                d.cancel_step();
                true
            }
            _ => false,
        }
    }

    /// Is a hook paused in the debugger?
    pub fn is_paused(&self) -> bool {
        self.paused.is_some()
    }

    /// The entity whose hook is paused.
    pub fn paused_entity(&self) -> Option<EntityId> {
        self.paused.as_ref().map(|p| p.id)
    }

    /// Drops the paused call without running the rest of it (its entity's
    /// instance is going away, or the frame it belongs to is discarded).
    /// The instance returns to its slot only if the slot still waits for
    /// it; what the call already did stays done. Logs why.
    pub(crate) fn abandon_pause(&mut self, state: &mut GameState, why: &str) {
        let Some(PausedCall {
            id,
            serial,
            path,
            elapsed,
        }) = self.paused.take()
        else {
            return;
        };
        self.vm.abandon_paused();
        if let Some(d) = self.vm.debugger_mut() {
            d.cancel_step();
        }
        self.record(&path, elapsed);
        // Functions it called through handles that paused go too.
        while let Some(n) = state.nested_paused.pop() {
            let _ = finish_nested(state, n, Err(abandoned(&path)));
        }
        if let Some((_, _, instance)) = state.parked.take() {
            restore(state, id, serial, &path, instance);
        }
        state.log.info(
            "debugger",
            format!("abandoned the paused call of {path} (entity {id}): {why}"),
        );
    }

    /// Allows or forbids pausing (calls made while the simulation runs
    /// nested work, e.g. for an editor action, must not pause). Returns the
    /// previous setting.
    pub(crate) fn set_allow_pause(&mut self, allow: bool) -> bool {
        std::mem::replace(&mut self.allow_pause, allow)
    }

    pub(super) fn can_pause(&self) -> bool {
        self.allow_pause && self.paused.is_none() && self.vm.debugger().is_some()
    }

    /// Invokes a hook on one script instance of an entity like
    /// [`ScriptRuntime::call`], but the call may pause in the debugger.
    pub(crate) fn call_debuggable(
        &mut self,
        state: &mut GameState,
        id: EntityId,
        serial: u64,
        hook: Hook,
        args: &[Value],
    ) -> Flow {
        let hook_id = self.hook_id(hook);
        if !self.can_pause() {
            self.call_slot(state, id, serial, hook, hook_id, args);
            return Flow::Done;
        }
        let Some(slot) = state.slot_mut(id, serial) else {
            return Flow::Done;
        };
        if !slot
            .instance
            .as_ref()
            .is_some_and(|i| i.has_hook_id(hook_id))
        {
            return Flow::Done;
        }
        let Some(mut instance) = slot.instance.take() else {
            return Flow::Done;
        };
        let path = slot.path.clone();
        let scope = self.profile_scope(&path, hook.function_name(), id);
        let started = Instant::now();
        let previous = state.current_entity.replace(id);
        let result = instance.call_hook_debuggable(&mut self.vm, hook_id, args, state);
        state.current_entity = previous;
        self.profile_end(scope);
        let flow = self.settle(
            state,
            (id, serial),
            path,
            instance,
            started.elapsed(),
            result.map(|o| match o {
                CallOutcome::Done(_) => CallOutcome::Done(()),
                CallOutcome::Paused => CallOutcome::Paused,
            }),
        );
        self.apply_rules(state, flow)
    }

    /// Calls a function of one script instance of an entity (a signal's
    /// connected function); the call may pause in the debugger. Without a
    /// working instance nothing runs.
    pub(crate) fn call_function_debuggable(
        &mut self,
        state: &mut GameState,
        id: EntityId,
        serial: u64,
        function: &str,
        args: &[Value],
    ) -> Flow {
        let Some(slot) = state.slot_mut(id, serial) else {
            return Flow::Done;
        };
        let Some(mut instance) = slot.instance.take() else {
            return Flow::Done;
        };
        let path = slot.path.clone();
        let started = Instant::now();
        let previous = state.current_entity.replace(id);
        let result = if self.can_pause() {
            instance.call_debuggable(&mut self.vm, function, args, state)
        } else {
            instance
                .call(&mut self.vm, function, args, state)
                .map(CallOutcome::Done)
        };
        state.current_entity = previous;
        let flow = self.settle(
            state,
            (id, serial),
            path,
            instance,
            started.elapsed(),
            result.map(|o| match o {
                CallOutcome::Done(_) => CallOutcome::Done(()),
                CallOutcome::Paused => CallOutcome::Paused,
            }),
        );
        self.apply_rules(state, flow)
    }

    /// Delivers a message to one script instance like
    /// [`ScriptRuntime::deliver_slot`], but the handler may pause. The
    /// delivery outcome is known even when it pauses.
    pub(crate) fn deliver_debuggable(
        &mut self,
        state: &mut GameState,
        id: EntityId,
        serial: u64,
        msg: &Message,
    ) -> (Option<Delivery>, Flow) {
        if !self.can_pause() {
            return (self.deliver_slot(state, id, serial, msg), Flow::Done);
        }
        let Some(slot) = state.slot_mut(id, serial) else {
            return (None, Flow::Done);
        };
        let Some(mut instance) = slot.instance.take() else {
            return (None, Flow::Done);
        };
        let path = slot.path.clone();
        let scope = self.profile_scope(&path, super::MESSAGE_FUNCTION, id);
        let started = Instant::now();
        let previous = state.current_entity.replace(id);
        let result = instance.deliver_message_debuggable(&mut self.vm, msg, state);
        state.current_entity = previous;
        self.profile_end(scope);
        let delivery = match &result {
            Ok(CallOutcome::Done(d)) => *d,
            Ok(CallOutcome::Paused) | Err(_) => Delivery::Delivered,
        };
        if delivery != Delivery::Delivered {
            // Nothing ran.
            if let Some(slot) = state.slot_mut(id, serial) {
                slot.instance = Some(instance);
            }
            return (Some(delivery), Flow::Done);
        }
        let flow = self.settle(
            state,
            (id, serial),
            path,
            instance,
            started.elapsed(),
            result.map(|o| match o {
                CallOutcome::Done(_) => CallOutcome::Done(()),
                CallOutcome::Paused => CallOutcome::Paused,
            }),
        );
        (Some(Delivery::Delivered), self.apply_rules(state, flow))
    }

    /// Continues the paused hook (see [`Resume`]). Returns
    /// [`Flow::Paused`] if it paused again. Without a paused hook this does
    /// nothing.
    pub(crate) fn resume(&mut self, state: &mut GameState, how: Resume) -> Flow {
        let flow = self.resume_once(state, how);
        self.apply_rules(state, flow)
    }

    /// Breakpoint rules: while the call is paused at a breakpoint whose
    /// rule says not to stop, it goes on ([`Resume::Skip`]). Returns how
    /// the call ended up.
    pub(super) fn apply_rules(&mut self, state: &mut GameState, mut flow: Flow) -> Flow {
        while flow == Flow::Paused && self.rule_skips(state) {
            flow = self.resume_once(state, Resume::Skip);
        }
        flow
    }

    /// Checks the rule of the breakpoint the call is paused at (counting
    /// the hit, writing a logpoint's message). `true` when it must not
    /// stop there.
    fn rule_skips(&mut self, state: &mut GameState) -> bool {
        if self.rules.by_path.is_empty() {
            return false;
        }
        let levels = self.levels(state);
        let Some(level) = levels.first() else {
            return false;
        };
        if level.vm.pause_reason() != Some(&PauseReason::Breakpoint) {
            return false;
        }
        let Some(top) = level.instance.paused_stack(level.vm).into_iter().next() else {
            return false;
        };
        let Some(rule) = self
            .rules
            .by_path
            .get(&top.path)
            .and_then(|r| r.get(&top.line))
            .cloned()
        else {
            return false;
        };
        let at = format!("{}:{}", top.path, top.line);
        if let Some(cond) = &rule.condition {
            match self.eval_paused(state, 0, cond) {
                Ok(Value::Bool(true)) => {}
                Ok(Value::Bool(false)) => return true,
                Ok(other) => {
                    state.log.warn(
                        at,
                        format!(
                            "breakpoint condition `{cond}` gave {}, not a bool: stopped here",
                            spark::debug::summary(&other)
                        ),
                    );
                    return false;
                }
                Err(e) => {
                    state.log.warn(
                        at,
                        format!("breakpoint condition `{cond}` failed ({e}): stopped here"),
                    );
                    return false;
                }
            }
        }
        let hits = self.rules.hits.entry((top.path, top.line)).or_insert(0);
        *hits = hits.saturating_add(1);
        if rule.hit_count.is_some_and(|h| !h.stops(*hits)) {
            return true;
        }
        let Some(msg) = &rule.log else {
            return false;
        };
        let mut out = String::new();
        for (is_expr, part) in log_parts(msg) {
            if is_expr {
                match self.eval_paused(state, 0, &part) {
                    Ok(v) => out.push_str(&log_text(&v)),
                    Err(e) => out.push_str(&format!("<{}: {e}>", part.trim())),
                }
            } else {
                out.push_str(&part);
            }
        }
        state.log.info(at, out);
        true
    }

    /// Runs the paused call on once (see [`ScriptRuntime::resume`]). When
    /// functions it called through script handles paused, the innermost
    /// runs on first; each one that finishes hands its result to its
    /// caller, which goes on (a step that ran past the end of the called
    /// function stops at the caller's next line).
    fn resume_once(&mut self, state: &mut GameState, how: Resume) -> Flow {
        if state.nested_paused.is_empty() {
            return self.resume_hook(state, how, None);
        }
        let mut result = None;
        while let Some(mut n) = state.nested_paused.pop() {
            let r = match result.take() {
                None => {
                    // Breakpoints may have changed while it was paused;
                    // the step comes from `how`.
                    if let Some(d) = self.vm.debugger() {
                        n.vm.set_debugger(Some(d.for_nested_call()));
                    }
                    if nested_waiting(state, &n) {
                        state.current_entity = Some(n.id);
                        n.instance.resume(&mut n.vm, state, how)
                    } else {
                        Err(spark::RuntimeError::new(
                            "its entity's script went away while it was paused",
                            &n.path,
                        ))
                    }
                }
                Some(r) => {
                    state.current_entity = Some(n.id);
                    n.instance.resume_with_result(&mut n.vm, state, how, r)
                }
            };
            if matches!(r, Ok(CallOutcome::Paused)) {
                for line in n.vm.take_output() {
                    state.log.info(&n.path, line);
                }
                crate::messages::queue_messages(state, n.vm.take_messages());
                state.nested_paused.push(n);
                return Flow::Paused;
            }
            result = Some(finish_nested(
                state,
                n,
                r.map(|o| match o {
                    CallOutcome::Done(v) => v,
                    CallOutcome::Paused => Value::Unit,
                }),
            ));
        }
        self.resume_hook(state, how, result)
    }

    /// Runs the paused hook on once; `result` is the result of the handle
    /// call it waits for, if it waits for one.
    fn resume_hook(
        &mut self,
        state: &mut GameState,
        how: Resume,
        result: Option<Result<Value, String>>,
    ) -> Flow {
        let Some(p) = self.paused.as_ref() else {
            return Flow::Done;
        };
        // The slot must still wait for this instance: the entity may have
        // been destroyed or given another script while it was paused.
        let waiting = state
            .instances
            .get(&p.id)
            .and_then(|slots| slots.iter().find(|s| s.serial == p.serial))
            .is_some_and(|s| s.path == p.path && s.instance.is_none());
        if !waiting {
            self.abandon_pause(state, "its entity's script went away");
            return Flow::Done;
        }
        let Some(PausedCall {
            id,
            serial,
            path,
            elapsed,
        }) = self.paused.take()
        else {
            return Flow::Done;
        };
        let Some((_, _, mut instance)) = state.parked.take() else {
            // Unreachable by construction (both are set together); never
            // leave the VM suspended without its instance.
            self.vm.abandon_paused();
            return Flow::Done;
        };
        let started = Instant::now();
        let previous = state.current_entity.replace(id);
        let result = match result {
            Some(r) => instance.resume_with_result(&mut self.vm, state, how, r),
            None => instance.resume(&mut self.vm, state, how),
        };
        state.current_entity = previous;
        if !matches!(result, Ok(CallOutcome::Paused)) {
            self.call_origin = None;
        }
        self.settle(
            state,
            (id, serial),
            path,
            instance,
            elapsed + started.elapsed(),
            result.map(|o| match o {
                CallOutcome::Done(_) => CallOutcome::Done(()),
                CallOutcome::Paused => CallOutcome::Paused,
            }),
        )
    }

    /// Finishes a debuggable call: parks it if it paused, otherwise records
    /// its cost, reports its error and puts the instance back.
    pub(super) fn settle(
        &mut self,
        state: &mut GameState,
        (id, serial): (EntityId, u64),
        path: String,
        instance: Instance<GameState>,
        elapsed: Duration,
        result: Result<CallOutcome<()>, spark::RuntimeError>,
    ) -> Flow {
        // Output and messages produced before a pause are delivered now.
        self.flush_prints(state, &path);
        match result {
            Ok(CallOutcome::Paused) => {
                state.parked = Some((id, serial, instance));
                self.paused = Some(PausedCall {
                    id,
                    serial,
                    path,
                    elapsed,
                });
                Flow::Paused
            }
            other => {
                self.record(&path, elapsed);
                if let Err(e) = other {
                    self.report(state, id, &path, &e);
                }
                restore(state, id, serial, &path, instance);
                Flow::Done
            }
        }
    }

    /// The paused call: entity, script, reason and stack.
    pub fn pause_info(&self, state: &GameState) -> Option<DebugPause> {
        self.paused.as_ref()?;
        let levels = self.levels(state);
        let top = levels.first()?;
        let (reason, error) = match top.vm.pause_reason() {
            Some(PauseReason::Breakpoint) => ("breakpoint", None),
            Some(PauseReason::Step) => ("step", None),
            Some(PauseReason::Requested) => ("pause", None),
            Some(PauseReason::Error(e)) => ("error", Some(e.message.clone())),
            Some(PauseReason::Warning(e)) => ("warning", Some(e.message.clone())),
            None => ("pause", None),
        };
        // The innermost call's frames, then each caller's (whose top frame
        // is at the handle call).
        let frames = levels
            .iter()
            .flat_map(|l| l.instance.paused_stack(l.vm))
            .map(|f| DebugFrame {
                function: f.function,
                path: f.path,
                line: f.line,
                col: f.col,
            })
            .collect();
        Some(DebugPause {
            entity: top.id.0,
            entity_name: state.world.name(top.id),
            script: top.path.to_string(),
            reason: reason.to_string(),
            error,
            frames,
            origin: self.call_origin.as_deref().cloned(),
        })
    }

    /// Locals of frame `frame` (0 = innermost) of the paused call, and the
    /// script's variables.
    ///
    /// # Errors
    /// Fails when nothing is paused or the frame does not exist.
    pub fn debug_scopes(&self, state: &GameState, frame: usize) -> Result<DebugScopes, String> {
        self.paused_instance(state)?;
        let levels = self.levels(state);
        let (level, local) = frame_level(&levels, frame)
            .ok_or_else(|| format!("the paused call has no frame {frame}"))?;
        let l = &levels[level];
        let locals = l
            .instance
            .paused_locals(l.vm, local)
            .ok_or_else(|| format!("the paused call has no frame {frame}"))?;
        Ok(DebugScopes {
            frame,
            locals: locals.iter().map(DebugVar::from).collect(),
            globals: l
                .instance
                .debug_globals()
                .iter()
                .map(DebugVar::from)
                .collect(),
        })
    }

    /// Evaluates a watch expression ([`spark::watch`]) in frame `frame` of
    /// the paused call. Entity properties (`other.name`, `self.position`)
    /// are read through their registered getters, which only read the
    /// game state.
    ///
    /// # Errors
    /// Fails when nothing is paused or the expression cannot be evaluated.
    pub fn debug_watch(
        &self,
        state: &mut GameState,
        frame: usize,
        expr: &str,
    ) -> Result<DebugVar, String> {
        let value = self.eval_paused(state, frame, expr)?;
        Ok(VarNode::build(expr.trim(), None, &value).into())
    }

    /// Evaluates a watch expression against the script variables of
    /// entity `id` while the game runs (between frames; nothing is
    /// paused): live watches, sampled each frame. The scripts of the
    /// entity are tried in order; the first that knows every name the
    /// expression uses gives the value. Like paused watches, evaluation
    /// only reads (variables, fields, entity properties through their
    /// getters) and cannot change the game.
    ///
    /// # Errors
    /// A script is paused, the entity runs no script, or no script of it
    /// can evaluate the expression.
    pub fn live_watch(
        &self,
        state: &mut GameState,
        id: EntityId,
        expr: &str,
    ) -> Result<DebugVar, String> {
        if self.paused.is_some() {
            return Err("a script is paused: watches show its frame".to_string());
        }
        let serials: Vec<u64> = state
            .instances
            .get(&id)
            .map(|slots| slots.iter().map(|s| s.serial).collect())
            .unwrap_or_default();
        if serials.is_empty() {
            return Err(format!("entity {id} runs no script"));
        }
        let registry = &self.registry;
        let mut last = None;
        for serial in serials {
            let Some(instance) = state.slot_mut(id, serial).and_then(|s| s.instance.take()) else {
                continue;
            };
            let parked = (id, serial, &instance);
            let result = instance.eval_watch_with(&self.vm, None, expr, &mut |v, name| {
                registry
                    .read_property(state, v, name)
                    .or_else(|| handle_member(state, parked, v, name))
            });
            if let Some(slot) = state.slot_mut(id, serial) {
                slot.instance = Some(instance);
            }
            match result {
                Ok(v) => return Ok(VarNode::build(expr.trim(), None, &v).into()),
                Err(e) if spark::watch::is_unknown_name(&e) => last = Some(e),
                Err(e) => return Err(e),
            }
        }
        Err(last.unwrap_or_else(|| format!("entity {id} has no script to read")))
    }

    /// Evaluates `expr` in frame `frame` of the paused call (see
    /// [`ScriptRuntime::debug_watch`]).
    fn eval_paused(
        &self,
        state: &mut GameState,
        frame: usize,
        expr: &str,
    ) -> Result<Value, String> {
        self.paused_instance(state)?;
        let (level, local) = {
            let levels = self.levels(state);
            frame_level(&levels, frame)
                .ok_or_else(|| format!("the paused call has no frame {frame}"))?
        };
        let registry = &self.registry;
        // A frame of a function called through a handle: that call's
        // instance and VM (set aside meanwhile, always put back).
        let nested = state.nested_paused.len();
        if level < nested {
            let index = nested - 1 - level;
            let n = state.nested_paused.remove(index);
            let parked = (n.id, n.serial, &n.instance);
            let result = n
                .instance
                .eval_watch_with(&n.vm, Some(local), expr, &mut |v, name| {
                    registry
                        .read_property(state, v, name)
                        .or_else(|| handle_member(state, parked, v, name))
                });
            state.nested_paused.insert(index, n);
            return result;
        }
        // The getters take the whole state; the paused instance is set
        // aside meanwhile and always put back.
        let Some((id, serial, instance)) = state.parked.take() else {
            return Err("no script is paused".to_string());
        };
        let parked = (id, serial, &instance);
        let result = instance.eval_watch_with(&self.vm, Some(local), expr, &mut |v, name| {
            registry
                .read_property(state, v, name)
                .or_else(|| handle_member(state, parked, v, name))
        });
        state.parked = Some((id, serial, instance));
        result
    }

    /// The paused calls, innermost first: functions called through script
    /// handles that paused (each on its own VM), then the paused hook.
    fn levels<'a>(&'a self, state: &'a GameState) -> Vec<Level<'a>> {
        let mut out: Vec<Level<'a>> = state
            .nested_paused
            .iter()
            .rev()
            .map(|n| Level {
                id: n.id,
                path: &n.path,
                instance: &n.instance,
                vm: &n.vm,
            })
            .collect();
        if let (Some(p), Some((_, _, instance))) = (&self.paused, &state.parked) {
            out.push(Level {
                id: p.id,
                path: &p.path,
                instance,
                vm: &self.vm,
            });
        }
        out
    }

    fn paused_instance<'a>(&self, state: &'a GameState) -> Result<&'a Instance<GameState>, String> {
        match (&self.paused, &state.parked) {
            (Some(_), Some((_, _, instance))) => Ok(instance),
            _ => Err("no script is paused".to_string()),
        }
    }
}

/// Reads a public script variable through an entity value for a watch:
/// `h.health` where `h = other.script(health)` (a handle is its entity at
/// run time), as the compiler reads it through the handle. The entity's
/// scripts are searched for a `pub`/`export` variable `name` (the paused
/// instance included, which is out of its slot meanwhile); `h.entity` is
/// the entity itself. `None` when no script of the entity has such a
/// variable, an error when several have (the watch should name the
/// script's variable through a narrower expression).
fn handle_member(
    state: &GameState,
    parked: (EntityId, u64, &Instance<GameState>),
    v: &Value,
    name: &str,
) -> Option<Result<Value, String>> {
    let id = EntityId(v.as_entity()?);
    let slots = state.instances.get(&id)?;
    let instances: Vec<(&str, &Instance<GameState>)> = slots
        .iter()
        .filter_map(|s| {
            let i = s
                .instance
                .as_ref()
                .or_else(|| (parked.0 == id && parked.1 == s.serial).then_some(parked.2))?;
            Some((s.path.as_str(), i))
        })
        .collect();
    if name == "entity" {
        return (!instances.is_empty()).then(|| Ok(v.clone()));
    }
    let found: Vec<(&str, &Value)> = instances
        .iter()
        .filter(|(_, i)| i.module().interface().variable(name).is_some())
        .filter_map(|(p, i)| Some((*p, i.get_global(name)?)))
        .collect();
    match found.as_slice() {
        [] => None,
        [(_, value)] => Some(Ok((*value).clone())),
        several => Some(Err(format!(
            "several scripts of entity {id} have a public `{name}`: {}",
            several
                .iter()
                .map(|(p, _)| *p)
                .collect::<Vec<_>>()
                .join(", ")
        ))),
    }
}

/// One paused call of the chain (see [`ScriptRuntime::levels`]).
struct Level<'a> {
    id: EntityId,
    path: &'a str,
    instance: &'a Instance<GameState>,
    vm: &'a spark::Vm,
}

/// The level holding frame `frame` of the combined stack (innermost
/// first), and the frame's index in that level's own stack.
fn frame_level(levels: &[Level<'_>], frame: usize) -> Option<(usize, usize)> {
    let mut rest = frame;
    for (i, l) in levels.iter().enumerate() {
        let n = l.instance.paused_stack(l.vm).len();
        if rest < n {
            return Some((i, rest));
        }
        rest -= n;
    }
    None
}

/// Does the slot of a paused handle-called function still wait for its
/// instance (the entity may be destroyed or have another script now)?
fn nested_waiting(state: &GameState, n: &crate::state::NestedPause) -> bool {
    state
        .instances
        .get(&n.id)
        .and_then(|slots| slots.iter().find(|s| s.serial == n.serial))
        .is_some_and(|s| s.path == n.path && s.instance.is_none())
}

/// The error of a paused function whose caller's call was abandoned.
fn abandoned(path: &str) -> spark::RuntimeError {
    spark::RuntimeError::new("the paused call that called it was abandoned", path)
}

/// Ends a paused handle-called function (finished, failed or abandoned):
/// puts its instance and VM back and returns the result its caller gets.
fn finish_nested(
    state: &mut GameState,
    n: crate::state::NestedPause,
    result: Result<Value, spark::RuntimeError>,
) -> Result<Value, String> {
    let crate::state::NestedPause {
        id,
        serial,
        path,
        function,
        instance,
        vm,
        caller_entity,
    } = n;
    crate::signals::finish_handle_call(
        state,
        crate::signals::HandleCall {
            id,
            serial,
            path: &path,
            function: &function,
            instance,
            vm,
            caller_entity,
        },
        result,
    )
}

/// Puts a finished or abandoned call's instance back into its entity's slot
/// if the slot still waits for it (same script, no instance). Otherwise the
/// instance is dropped: its entity went away or runs something else now.
fn restore(
    state: &mut GameState,
    id: EntityId,
    serial: u64,
    path: &str,
    instance: Instance<GameState>,
) {
    match state.slot_mut(id, serial) {
        Some(slot) if slot.path == path && slot.instance.is_none() => {
            slot.instance = Some(instance);
        }
        _ => log::debug!("dropped the instance of {path} for entity {id}: its slot changed"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn logpoint_messages_split_into_text_and_expressions() {
        let parts = log_parts("hp {hp} of {{max}} {a.b}{ open");
        assert_eq!(
            parts,
            vec![
                (false, "hp ".to_string()),
                (true, "hp".to_string()),
                (false, " of {max} ".to_string()),
                (true, "a.b".to_string()),
                (false, "{ open".to_string()),
            ]
        );
        assert!(log_parts("").is_empty());
    }

    #[test]
    fn hit_counts_and_rule_checks() {
        assert!(HitCount::Equals(3).stops(3) && !HitCount::Equals(3).stops(4));
        assert!(!HitCount::AtLeast(2).stops(1) && HitCount::AtLeast(2).stops(9));
        assert!(HitCount::Every(2).stops(4) && !HitCount::Every(2).stops(3));
        let rule = BreakpointRule {
            condition: Some("  ".into()),
            log: Some(" x ".into()),
            ..BreakpointRule::default()
        };
        assert_eq!(rule.normalized().condition, None);
        assert_eq!(rule.normalized().log.as_deref(), Some("x"));
        assert!(BreakpointRule::default().is_plain());
        assert!(
            BreakpointRule {
                hit_count: Some(HitCount::Every(0)),
                ..BreakpointRule::default()
            }
            .validate()
            .is_err()
        );
        assert!(
            BreakpointRule {
                log: Some("x".repeat(MAX_LOG_MESSAGE + 1)),
                ..BreakpointRule::default()
            }
            .validate()
            .is_err()
        );
        let json = serde_json::to_string(&BreakpointRule {
            condition: Some("hp < 0".into()),
            hit_count: Some(HitCount::AtLeast(3)),
            log: None,
        })
        .unwrap();
        assert_eq!(json, r#"{"condition":"hp < 0","hit_count":{"at_least":3}}"#);
        assert_eq!(
            serde_json::from_str::<BreakpointRule>(&json)
                .unwrap()
                .describe(),
            "when hp < 0 · from hit 3 on"
        );
    }
}
