//! Script handles and signals: how scripts reach each other.
//!
//! An entity runs an ordered list of scripts. Scripts talk to each other
//! in three ways, from loosest to tightest:
//!
//! * **Messages** (`send`/`broadcast`, [`crate::messages`]): queued values
//!   delivered once per frame, for anything that does not need an answer.
//! * **Signals** (`signal opened(by: entity)`, `opened.emit(self)`): an
//!   event a script announces without knowing who listens. Listeners are
//!   connected in the editor's Events section (saved in the scene as
//!   [`ember_core::SignalConnection`]s, like UnityEvents or Godot's saved
//!   connections) or in code (`door.opened.connect(on_open)`). Emitting
//!   queues the signal; its connected functions run **right after the call
//!   that emitted it returns**, in connection order (editor connections
//!   first), each as an ordinary top-level call of its instance, so the
//!   debugger stops in them and a listener may emit signals of its own
//!   (delivered depth-first, at most [`MAX_SIGNAL_CALLS_PER_FRAME`] calls a
//!   frame so a feedback loop cannot hang the game). `world.destroy` only
//!   schedules the destruction for the end of the frame, so an emitter that
//!   destroys itself right after `died.emit()` (the Health template) still
//!   reaches every connected function, including ones on the dying entity
//!   itself; its handles already report `valid() == false`.
//! * **Handles** (`other.script(health).damage(5.0)`): synchronous reads,
//!   writes and calls of another instance's public members. The compiler
//!   checks them against the other script's interface; at run time a call
//!   runs the other instance on a spare VM (one per nesting level, at most
//!   [`MAX_HANDLE_DEPTH`] deep), because the calling VM is busy with the
//!   caller. An instance that is itself running (it called, directly or
//!   indirectly, the script now calling back) cannot be entered again:
//!   that is a runtime error pointing at signals or messages for the way
//!   back. Under the debugger a handle call made from a debuggable hook
//!   is itself debuggable: when it pauses, the call is kept in
//!   `GameState::nested_paused` and the caller pauses at the handle call
//!   until it finishes (see `scripts::debug`).
//!
//! Determinism: handle calls run immediately in program order; signals are
//! delivered in emit order, connections in a fixed order; nothing depends
//! on hash order.

use std::collections::VecDeque;
use std::rc::Rc;

use ember_core::{EntityId, FieldValue, Script, SignalConnection};
use spark::{HostRegistry, ScriptCall, ScriptOp, Type, Value, Vm, VmConfig};

use crate::bindings::field_value;
use crate::scripts::ScriptRuntime;
use crate::state::{CodeConnection, GameState, PendingSignal};

/// Deepest nesting of calls through script handles (a calls b calls c ...).
pub const MAX_HANDLE_DEPTH: usize = 32;

/// Most signals waiting for delivery; emitting more is a runtime error.
pub const MAX_PENDING_SIGNALS: usize = 4096;

/// Most connected-function calls signals make in one frame; the rest of
/// the frame's signals are dropped with a warning.
pub const MAX_SIGNAL_CALLS_PER_FRAME: usize = 16_384;

/// Most connections made in code that can exist at once.
pub const MAX_CODE_CONNECTIONS: usize = 65_536;

/// Frames of the sending code kept with a signal or message for the
/// debugger.
pub const MAX_ORIGIN_FRAMES: usize = 16;

/// Signal deliveries remembered for the debugger ([`GameState::recent_signals`]).
pub const SIGNAL_LOG_LEN: usize = 64;

/// One delivered signal call, for the debugger.
#[derive(Clone, Debug, PartialEq, serde::Serialize)]
pub struct SignalRecord {
    /// Frame number ([`ember_core::time::Time::frame`]).
    pub frame: u64,
    /// Emitting entity.
    pub source: EntityId,
    /// Its name when it emitted: the debugger still names the entity
    /// after it is destroyed.
    pub source_name: String,
    /// Emitting script.
    pub script: String,
    /// The signal.
    pub signal: String,
    /// Entity whose function ran.
    pub target: EntityId,
    /// Its name when the function ran.
    pub target_name: String,
    /// The function's script.
    pub target_script: String,
    /// The function.
    pub function: String,
    /// Connected in the editor (otherwise in code).
    pub editor: bool,
}

/// Enables script handles and signals in the engine's registry.
pub(crate) fn register(r: &mut HostRegistry<GameState>) {
    r.enable_script_handles(handle_op);
}

/// Sets the instruction budget of calls through handles (the budget of
/// every hook call).
pub(crate) fn set_budget(state: &mut GameState, budget: u64) {
    state.nested.budget = Some(budget);
}

/// The display name of a script path (`scripts/health.spk` → `health`).
fn script_name(path: &str) -> &str {
    if let Some((_, interface)) = path.split_once('#') {
        return interface;
    }
    let file = path.rsplit('/').next().unwrap_or(path);
    file.split('.').next().unwrap_or(file)
}

fn entity_arg(args: &[Value], i: usize) -> Result<EntityId, String> {
    args.get(i)
        .and_then(Value::as_entity)
        .map(EntityId)
        .ok_or_else(|| "expected an entity".to_string())
}

/// The serial of the first script instance of `id` running `path`.
fn find_slot(state: &GameState, id: EntityId, path: &str) -> Result<(u64, bool), String> {
    if !state.is_alive(id) {
        return Err(if id.is_valid() {
            format!("entity {id} does not exist (it was destroyed)")
        } else {
            format!(
                "the entity is not set, so it has no `{}` script",
                script_name(path)
            )
        });
    }
    state
        .instances
        .get(&id)
        .and_then(|slots| slots.iter().find(|s| s.answers(path)))
        .map(|s| (s.serial, s.failed))
        .ok_or_else(|| {
            let what = if path.contains('#') {
                format!("a script that implements `{}`", script_name(path))
            } else {
                format!("the `{}` script", script_name(path))
            };
            format!(
                "entity {id} (\"{}\") does not run {what} (check with `.valid()` first)",
                state.world.name(id),
            )
        })
}

/// The error for a handle use of an instance that is running.
fn busy(state: &GameState, id: EntityId, path: &str, what: &str) -> String {
    format!(
        "cannot {what} `{}` on entity {id} (\"{}\") while that script is running (it called the script that is calling back): use a signal or a message for this direction",
        script_name(path),
        state.world.name(id)
    )
}

/// The host side of every script-handle operation (see [`spark::ScriptOp`]).
fn handle_op(
    state: &mut GameState,
    call: &ScriptCall<'_>,
    args: &[Value],
) -> Result<Value, String> {
    match call.op {
        ScriptOp::Valid => {
            let id = entity_arg(args, 0)?;
            Ok(Value::Bool(
                state.is_alive(id)
                    && state.instances.get(&id).is_some_and(|slots| {
                        slots.iter().any(|s| s.answers(call.script) && !s.failed)
                    }),
            ))
        }
        ScriptOp::Get(name) => {
            let id = entity_arg(args, 0)?;
            let (serial, failed) = find_slot(state, id, call.script)?;
            if failed {
                return Err(format!(
                    "entity {id}'s `{}` script failed to compile",
                    script_name(call.script)
                ));
            }
            let slot = state
                .instances
                .get(&id)
                .and_then(|slots| slots.iter().find(|s| s.serial == serial));
            let instance = slot.and_then(|s| s.instance.as_ref()).or_else(|| {
                state
                    .parked
                    .as_ref()
                    .filter(|(p, s, _)| *p == id && *s == serial)
                    .map(|(_, _, i)| i)
            });
            let Some(instance) = instance else {
                return Err(busy(state, id, call.script, &format!("read `{name}` of")));
            };
            instance
                .get_global(name)
                .cloned()
                .ok_or_else(|| format!("`{}` has no variable `{name}`", script_name(call.script)))
        }
        ScriptOp::Set(name) => {
            let id = entity_arg(args, 0)?;
            let (serial, failed) = find_slot(state, id, call.script)?;
            if failed {
                return Err(format!(
                    "entity {id}'s `{}` script failed to compile",
                    script_name(call.script)
                ));
            }
            let value = args.get(1).cloned().unwrap_or_default();
            if let Value::Float(f) = value
                && !f.is_finite()
            {
                return Err(format!("`{name}` must be finite, got {f}"));
            }
            let Some(slot) = state.slot_mut(id, serial) else {
                return Err(format!("entity {id} has no running script"));
            };
            match slot.instance.as_mut() {
                Some(instance) => instance
                    .set_global(name, value)
                    .map(|()| Value::Unit)
                    .map_err(|e| e.to_string()),
                None => Err(busy(state, id, call.script, &format!("assign `{name}` of"))),
            }
        }
        ScriptOp::Call(function) => {
            let id = entity_arg(args, 0)?;
            call_through_handle(state, id, call.script, function, &args[1..], call.debugger)
        }
        ScriptOp::Emit(signal) => {
            let id = entity_arg(args, 0)?;
            if state.signals.len() >= MAX_PENDING_SIGNALS {
                return Err(format!(
                    "too many signals waiting for delivery (at most {MAX_PENDING_SIGNALS})"
                ));
            }
            let source_name = state.world.name(id);
            state.signals.push_back(PendingSignal {
                source: id,
                script: call.script.to_string(),
                source_name,
                signal: signal.to_string(),
                args: args[1..].iter().map(Value::deep_clone).collect(),
                site: origin_frames(call.site),
            });
            Ok(Value::Unit)
        }
        ScriptOp::Connect {
            signal,
            target,
            function,
        } => {
            let source = entity_arg(args, 0)?;
            let target_id = entity_arg(args, 1)?;
            find_slot(state, source, call.script)?;
            if !state.is_alive(target_id) {
                return Err(format!(
                    "cannot connect `{signal}` to `{function}`: entity {target_id} does not exist"
                ));
            }
            let c = CodeConnection {
                source,
                script: call.script.to_string(),
                signal: signal.to_string(),
                target: target_id,
                target_script: target.to_string(),
                function: function.to_string(),
                value: None,
            };
            if !state.code_connections.contains(&c) {
                if state.code_connections.len() >= MAX_CODE_CONNECTIONS {
                    return Err(format!(
                        "too many signal connections made in code (at most {MAX_CODE_CONNECTIONS})"
                    ));
                }
                state.code_connections.push(c);
            }
            Ok(Value::Unit)
        }
        ScriptOp::ConnectValue {
            signal,
            target,
            function,
        } => {
            let source = entity_arg(args, 0)?;
            let target_id = entity_arg(args, 1)?;
            find_slot(state, source, call.script)?;
            let value = args.get(2).cloned().unwrap_or_default();
            let c = CodeConnection {
                source,
                script: call.script.to_string(),
                signal: signal.to_string(),
                target: target_id,
                target_script: target.to_string(),
                function: function.to_string(),
                value: Some(value),
            };
            if state.code_connections.len() >= MAX_CODE_CONNECTIONS {
                return Err(format!(
                    "too many signal connections made in code (at most {MAX_CODE_CONNECTIONS})"
                ));
            }
            state.code_connections.push(c);
            Ok(Value::Unit)
        }
        ScriptOp::Disconnect {
            signal,
            target,
            function,
        } => {
            let source = entity_arg(args, 0)?;
            let target_id = entity_arg(args, 1)?;
            state.code_connections.retain(|c| {
                !(c.source == source
                    && c.script == call.script
                    && c.signal == **signal
                    && c.target == target_id
                    && c.target_script == **target
                    && c.function == **function)
            });
            Ok(Value::Unit)
        }
    }
}

/// Runs `function` of the `path` instance on `id` on a spare VM.
///
/// With `debugger` (the calling code runs in a debuggable call, see
/// [`spark::ScriptCall::debugger`]) the function runs as a debuggable call
/// too: when it pauses, it is kept in [`GameState::nested_paused`] (its
/// instance out of its slot, the nesting depth and current entity as they
/// are inside it) and the calling call pauses at the handle call;
/// `scripts::debug` continues it and hands its result back.
fn call_through_handle(
    state: &mut GameState,
    id: EntityId,
    path: &str,
    function: &str,
    args: &[Value],
    debugger: Option<&spark::Debugger>,
) -> Result<Value, String> {
    let (serial, failed) = find_slot(state, id, path)?;
    if failed {
        return Err(format!(
            "entity {id}'s `{}` script failed to compile",
            script_name(path)
        ));
    }
    if state.nested.depth >= MAX_HANDLE_DEPTH {
        return Err(format!(
            "calls through script handles nest too deep (at most {MAX_HANDLE_DEPTH})"
        ));
    }
    let Some(mut instance) = state.slot_mut(id, serial).and_then(|s| s.instance.take()) else {
        return Err(busy(state, id, path, &format!("call `{function}` of")));
    };
    let budget = state.nested.budget;
    let mut vm = state.nested.spare.pop().unwrap_or_else(|| {
        Vm::with_config(VmConfig {
            instruction_budget: budget,
            ..VmConfig::default()
        })
    });
    state.nested.depth += 1;
    let previous = state.current_entity.replace(id);
    let result = match debugger {
        Some(d) => {
            vm.set_debugger(Some(d.for_nested_call()));
            // Calls it makes through handles that pause are kept first:
            // this call goes before them (outermost first).
            let outer = state.nested_paused.len();
            match instance.call_debuggable(&mut vm, function, args, state) {
                Ok(spark::CallOutcome::Paused) => {
                    // Output and messages so far go out now, like a paused
                    // hook's.
                    flush_nested(state, path, &mut vm);
                    state.nested_paused.insert(
                        outer,
                        crate::state::NestedPause {
                            id,
                            serial,
                            path: path.to_string(),
                            function: function.to_string(),
                            instance,
                            vm,
                            caller_entity: previous,
                        },
                    );
                    return Err(spark::PAUSED_IN_CALL.to_string());
                }
                Ok(spark::CallOutcome::Done(v)) => Ok(v),
                Err(e) => Err(e),
            }
        }
        None => instance.call(&mut vm, function, args, state),
    };
    finish_handle_call(
        state,
        HandleCall {
            id,
            serial,
            path,
            function,
            instance,
            vm,
            caller_entity: previous,
        },
        result,
    )
}

/// A call through a script handle that is over: what to put back.
pub(crate) struct HandleCall<'a> {
    pub(crate) id: EntityId,
    pub(crate) serial: u64,
    pub(crate) path: &'a str,
    pub(crate) function: &'a str,
    pub(crate) instance: spark::Instance<GameState>,
    pub(crate) vm: Vm,
    pub(crate) caller_entity: Option<EntityId>,
}

/// Delivers the output and messages of a nested call's VM.
fn flush_nested(state: &mut GameState, path: &str, vm: &mut Vm) {
    for line in vm.take_output() {
        state.log.info(path, line);
    }
    crate::messages::queue_messages(state, vm.take_messages());
}

/// Ends a call through a script handle (also one that paused in the
/// debugger and was continued to its end): restores the caller's entity
/// and nesting depth, returns the VM and the instance, and turns the
/// result into the handle call's.
pub(crate) fn finish_handle_call(
    state: &mut GameState,
    call: HandleCall<'_>,
    result: Result<Value, spark::RuntimeError>,
) -> Result<Value, String> {
    let HandleCall {
        id,
        serial,
        path,
        function,
        instance,
        mut vm,
        caller_entity,
    } = call;
    state.current_entity = caller_entity;
    state.nested.depth = state.nested.depth.saturating_sub(1);
    flush_nested(state, path, &mut vm);
    vm.set_debugger(None);
    vm.abandon_paused();
    state.nested.spare.push(vm);
    match state.slot_mut(id, serial) {
        Some(slot) if slot.instance.is_none() => slot.instance = Some(instance),
        _ => log::debug!("dropped the instance of {path} for entity {id}: its slot changed"),
    }
    result.map_err(|e| {
        let at = e
            .trace
            .first()
            .map(|f| format!(" ({}:{})", f.path, f.line))
            .unwrap_or_default();
        format!("in `{}.{function}`{at}: {}", script_name(path), e.message)
    })
}

/// The sending code's stack kept with a signal or message for the
/// debugger (its innermost [`MAX_ORIGIN_FRAMES`] frames).
pub(crate) fn origin_frames(trace: &[spark::TraceFrame]) -> Vec<crate::scripts::DebugFrame> {
    trace
        .iter()
        .take(MAX_ORIGIN_FRAMES)
        .map(|f| crate::scripts::DebugFrame {
            function: f.function.clone(),
            path: f.path.clone(),
            line: f.line,
            col: f.col,
        })
        .collect()
}

/// Forgets the code connections from or to an entity that went away.
pub(crate) fn forget_entity(state: &mut GameState, id: EntityId) {
    if state.code_connections.is_empty() {
        return;
    }
    state
        .code_connections
        .retain(|c| c.source != id && c.target != id);
}

/// Forgets the function values a reloaded script connected (they belong
/// to its old code).
pub(crate) fn forget_function_values(state: &mut GameState, target: EntityId, script: &str) {
    state
        .code_connections
        .retain(|c| c.value.is_none() || c.target != target || c.target_script != script);
}

/// The type a constant connection argument has in Spark.
fn field_type(v: &FieldValue) -> Type {
    match v {
        FieldValue::Bool(_) => Type::Bool,
        FieldValue::Int(_) => Type::Int,
        FieldValue::Float(_) => Type::Float,
        FieldValue::Str(_) => Type::Str,
        FieldValue::Vec2(_) => Type::Vec2,
        FieldValue::Vec3(_) => Type::Vec3,
        FieldValue::Quat(_) => Type::Quat,
        FieldValue::Entity(_) => Type::Entity,
    }
}

/// `values` converted to `params` (an `int` widens to a `float`), if they
/// fit exactly.
fn fit(values: Vec<Value>, params: &[Type]) -> Option<Vec<Value>> {
    if values.len() != params.len() {
        return None;
    }
    values
        .into_iter()
        .zip(params)
        .map(|(v, t)| v.coerce_to(t))
        .collect()
}

/// A connected function about to run: entity, slot serial, function,
/// arguments.
pub(crate) type SignalCall = (EntityId, u64, String, Vec<Value>);

/// Signals being delivered (see the module docs): the signals one call
/// emitted, and the connected functions of the one being delivered.
#[derive(Debug, Default)]
pub(crate) struct SignalPump {
    pending: VecDeque<PendingSignal>,
    calls: VecDeque<SignalCall>,
    /// Where the signal whose functions `calls` holds was emitted.
    origin: Option<Rc<crate::scripts::DebugOrigin>>,
    /// A connected function of this pump ran (so a pending step began in
    /// one, see `ScriptRuntime::end_step_after_signal`).
    pub(crate) ran: bool,
}

impl SignalPump {
    /// A pump for every signal emitted so far.
    pub(crate) fn take(state: &mut GameState) -> Box<Self> {
        Box::new(Self {
            pending: std::mem::take(&mut state.signals),
            calls: VecDeque::new(),
            origin: None,
            ran: false,
        })
    }

    /// A pump that runs `calls` (sequence event keys), then any signals they emit.
    pub(crate) fn with_calls(calls: Vec<SignalCall>) -> Box<Self> {
        Box::new(Self {
            pending: VecDeque::new(),
            calls: calls.into(),
            origin: None,
            ran: false,
        })
    }

    /// Where the signal of the call [`SignalPump::next`] returned last was
    /// emitted (`None` for sequence event keys).
    pub(crate) fn origin(&self) -> Option<Rc<crate::scripts::DebugOrigin>> {
        self.origin.clone()
    }

    /// The next connected function to call, or `None` when every signal
    /// of the pump was delivered.
    pub(crate) fn next(&mut self, state: &mut GameState) -> Option<SignalCall> {
        loop {
            if let Some(call) = self.calls.pop_front() {
                if state.signal_calls >= MAX_SIGNAL_CALLS_PER_FRAME {
                    let dropped = self.calls.len() + 1 + self.pending.len();
                    self.calls.clear();
                    self.pending.clear();
                    state.signals.clear();
                    state.log.warn(
                        "engine",
                        format!(
                            "signal budget exceeded: {dropped} signal call(s) dropped this frame (at most {MAX_SIGNAL_CALLS_PER_FRAME}; do connected functions emit signals in a loop?)"
                        ),
                    );
                    return None;
                }
                state.signal_calls += 1;
                return Some(call);
            }
            let signal = self.pending.pop_front()?;
            ScriptRuntime::wake_signal_waiters(
                state,
                signal.source,
                &signal.script,
                &signal.signal,
            );
            self.calls = receivers(state, &signal).into();
            self.origin = Some(Rc::new(crate::scripts::DebugOrigin {
                kind: crate::scripts::OriginKind::Signal,
                name: signal.signal.clone(),
                source: signal.source.0,
                source_name: signal.source_name.clone(),
                script: signal.script.clone(),
                frames: signal.site,
            }));
        }
    }
}

/// The script slot of `target` whose `function` a connection calls: the
/// slot running `script` (any slot when empty) that has the function
/// (public for editor connections), with its parameter types.
fn target_slot(
    state: &GameState,
    target: EntityId,
    script: &str,
    function: &str,
    public_only: bool,
) -> Option<(u64, String, Vec<Type>)> {
    state.instances.get(&target)?.iter().find_map(|slot| {
        if !script.is_empty() && slot.path != script {
            return None;
        }
        let module = slot.instance.as_ref()?.module();
        if public_only && !module.is_public_function(function) {
            return None;
        }
        let params = module.function_params(function)?.to_vec();
        Some((slot.serial, slot.path.clone(), params))
    })
}

/// A call of `pub fn function` on `target` for a sequence event key: the first script
/// slot that has it, with no arguments or with `argument` when it takes one `str`. `None`
/// when no script of the target has such a function.
pub(crate) fn function_call(
    state: &GameState,
    target: EntityId,
    function: &str,
    argument: &str,
) -> Option<SignalCall> {
    let (serial, _, params) = target_slot(state, target, "", function, true)?;
    let args = match params.as_slice() {
        [] => Vec::new(),
        [Type::Str] => vec![Value::str(argument)],
        _ => return None,
    };
    Some((target, serial, function.to_string(), args))
}

/// Identifies a scene connection for [`warn_once`].
fn connection_key(source: EntityId, signal: &str, c: &SignalConnection) -> String {
    format!("{source}:{signal}:{}:{}:{}", c.target, c.script, c.function)
}

/// Warns once (per play) about a connection that cannot work.
fn warn_once(state: &mut GameState, key: String, path: &str, message: String) {
    if state.connection_warned.len() < 1024 && state.connection_warned.insert(key) {
        state.log.warn(path, message);
    }
}

/// Every connected function of `signal`, with its arguments, in order:
/// the editor's connections of the emitting script, then the code
/// connections in the order they were made.
fn receivers(state: &mut GameState, signal: &PendingSignal) -> Vec<SignalCall> {
    let mut out = Vec::new();
    let editor: Vec<SignalConnection> = state
        .world
        .get::<Script>(signal.source)
        .and_then(|s| {
            s.slots()
                .find(|x| x.path == signal.script)
                .map(|x| x.connections.to_vec())
        })
        .unwrap_or_default()
        .into_iter()
        .filter(|c| c.signal == signal.signal)
        .collect();
    let frame = state.time.frame;
    let record = |state: &mut GameState, target, target_script: &str, function: &str, editor| {
        if state.signal_log.len() >= SIGNAL_LOG_LEN {
            state.signal_log.pop_front();
        }
        let target_name = state.world.name(target);
        state.signal_log.push_back(SignalRecord {
            frame,
            source: signal.source,
            source_name: signal.source_name.clone(),
            script: signal.script.clone(),
            signal: signal.signal.clone(),
            target,
            target_name,
            target_script: target_script.to_string(),
            function: function.to_string(),
            editor,
        });
    };
    for c in editor {
        let Some((serial, target_script, params)) =
            target_slot(state, c.target, &c.script, &c.function, true)
        else {
            if state.is_alive(c.target) && state.instances.contains_key(&c.target) {
                let name = state.world.name(c.target);
                warn_once(
                    state,
                    connection_key(signal.source, &signal.signal, &c),
                    &signal.script,
                    format!(
                        "entity {} ({}): the `{}` connection to \"{name}\".{} does nothing: no script of \"{name}\" has a `pub fn {}`",
                        signal.source,
                        state.world.name(signal.source),
                        signal.signal,
                        c.function,
                        c.function
                    ),
                );
            }
            continue;
        };
        let bound: Vec<Value> = c.args.iter().map(field_value).collect();
        let full: Vec<Value> = signal
            .args
            .iter()
            .cloned()
            .chain(bound.iter().cloned())
            .collect();
        let args = fit(full, &params).or_else(|| fit(bound, &params));
        match args {
            Some(args) => {
                record(state, c.target, &target_script, &c.function, true);
                out.push((c.target, serial, c.function.clone(), args));
            }
            None => {
                let name = state.world.name(c.target);
                warn_once(
                    state,
                    connection_key(signal.source, &signal.signal, &c),
                    &signal.script,
                    format!(
                        "entity {} ({}): the `{}` connection to \"{name}\".{} does nothing: the function's parameters do not match the signal's values and the connection's arguments",
                        signal.source,
                        state.world.name(signal.source),
                        signal.signal,
                        c.function
                    ),
                );
            }
        }
    }
    let code: Vec<CodeConnection> = state
        .code_connections
        .iter()
        .filter(|c| {
            c.source == signal.source && c.script == signal.script && c.signal == signal.signal
        })
        .cloned()
        .collect();
    for c in code {
        let Some((serial, target_script, params)) =
            target_slot(state, c.target, &c.target_script, &c.function, false)
        else {
            continue;
        };
        let args = match &c.value {
            // A function value: its dispatcher takes it first.
            Some(f) => params.get(1..).and_then(|rest| {
                let mut all = vec![f.clone()];
                all.extend(fit(signal.args.clone(), rest)?);
                Some(all)
            }),
            None if params.is_empty() => Some(Vec::new()),
            None => fit(signal.args.clone(), &params),
        };
        if let Some(args) = args {
            record(state, c.target, &target_script, &c.function, false);
            out.push((c.target, serial, c.function, args));
        }
    }
    out
}

impl ScriptRuntime {
    /// Checks the editor connections of a newly scripted entity against
    /// the scripts' interfaces and warns (once per play) about those that
    /// cannot work: an unknown signal, a missing target, no such `pub fn`
    /// on the target, or parameters that fit neither the signal's values
    /// plus the bound arguments nor the bound arguments alone.
    pub(crate) fn check_connections(
        &mut self,
        state: &mut GameState,
        id: EntityId,
        script: &Script,
    ) {
        for slot in script.slots() {
            if slot.connections.is_empty() || slot.disabled {
                continue;
            }
            let Some(module) = self.module(state, slot.path) else {
                continue;
            };
            for c in slot.connections {
                let key = connection_key(id, &c.signal, c);
                let problem = self.connection_problem(state, &module, c);
                if let Some(problem) = problem {
                    let msg = format!(
                        "entity {id} ({}): the Events connection `{}` → {}: {problem}",
                        state.world.name(id),
                        c.signal,
                        c.function
                    );
                    warn_once(state, key, slot.path, msg);
                }
            }
        }
    }

    /// What is wrong with an editor connection of a script compiled as
    /// `module`, if anything.
    fn connection_problem(
        &mut self,
        state: &mut GameState,
        module: &spark::Module<GameState>,
        c: &SignalConnection,
    ) -> Option<String> {
        let Some(sig) = module.interface().signal(&c.signal) else {
            return Some(format!(
                "`{}` declares no signal `{}`",
                script_name(module.path()),
                c.signal
            ));
        };
        let signal_types = sig.param_types();
        if !c.target.is_valid() || !state.world.contains(c.target) {
            return Some("the target entity is not set or does not exist".to_string());
        }
        let Some(target) = state.world.get::<Script>(c.target).map(|s| (*s).clone()) else {
            return Some(format!("\"{}\" has no script", state.world.name(c.target)));
        };
        let bound: Vec<Type> = c.args.iter().map(field_type).collect();
        let mut found = false;
        for slot in target.slots() {
            if slot.disabled || (!c.script.is_empty() && slot.path != c.script) {
                continue;
            }
            let Some(m) = self.module(state, slot.path) else {
                return Some(format!(
                    "\"{}\"'s script {} does not compile",
                    state.world.name(c.target),
                    slot.path
                ));
            };
            if let Some(f) = m.interface().function(&c.function) {
                found = true;
                if spark::connectable(&signal_types, &bound, &f.param_types()) {
                    return None;
                }
            }
        }
        Some(if found {
            format!(
                "`{}` does not take the signal's values {} followed by the connection's arguments, nor the arguments alone",
                c.function,
                sig.signature()
            )
        } else {
            format!(
                "no script of \"{}\" has a `pub fn {}`",
                state.world.name(c.target),
                c.function
            )
        })
    }
}

impl GameState {
    /// The last [`SIGNAL_LOG_LEN`] connected-function calls signals made,
    /// oldest first (shown by the debugger).
    pub fn recent_signals(&self) -> Vec<SignalRecord> {
        self.signal_log.iter().cloned().collect()
    }

    /// Connections made in code that are alive: `(source entity, signal,
    /// target entity, function)`.
    pub fn code_connections(&self) -> Vec<(EntityId, String, EntityId, String)> {
        self.code_connections
            .iter()
            .map(|c| (c.source, c.signal.clone(), c.target, c.function.clone()))
            .collect()
    }
}
