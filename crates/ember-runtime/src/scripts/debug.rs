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

use std::collections::BTreeMap;
use std::time::{Duration, Instant};

use ember_core::EntityId;
use serde::Serialize;
use spark::{
    CallOutcome, Debugger, Delivery, Instance, Message, PauseReason, Resume, VarNode, Variable,
};

use super::{Hook, ScriptRuntime};
use crate::state::GameState;

/// A hook call parked while it is paused in the debugger. Its instance is
/// kept in `GameState::parked`.
pub(crate) struct PausedCall {
    /// Entity whose script paused.
    id: EntityId,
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
        let Some(PausedCall { id, path, elapsed }) = self.paused.take() else {
            return;
        };
        self.vm.abandon_paused();
        if let Some(d) = self.vm.debugger_mut() {
            d.cancel_step();
        }
        self.record(&path, elapsed);
        if let Some((_, instance)) = state.parked.take() {
            restore(state, id, &path, instance);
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

    fn can_pause(&self) -> bool {
        self.allow_pause && self.paused.is_none() && self.vm.debugger().is_some()
    }

    /// Invokes a hook like [`ScriptRuntime::call`], but the call may pause
    /// in the debugger.
    pub(crate) fn call_debuggable(
        &mut self,
        state: &mut GameState,
        id: EntityId,
        hook: Hook,
        args: &[spark::Value],
    ) -> Flow {
        if !self.can_pause() {
            self.call(state, id, hook, args);
            return Flow::Done;
        }
        let hook_id = self.hook_id(hook);
        let Some(slot) = state.instances.get_mut(&id) else {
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
        let started = Instant::now();
        let previous = state.current_entity.replace(id);
        let result = instance.call_hook_debuggable(&mut self.vm, hook_id, args, state);
        state.current_entity = previous;
        self.settle(
            state,
            id,
            path,
            instance,
            started.elapsed(),
            result.map(|o| match o {
                CallOutcome::Done(_) => CallOutcome::Done(()),
                CallOutcome::Paused => CallOutcome::Paused,
            }),
        )
    }

    /// Delivers a message like [`ScriptRuntime::deliver_to`], but the
    /// handler may pause. The delivery outcome is known even when it
    /// pauses.
    pub(crate) fn deliver_debuggable(
        &mut self,
        state: &mut GameState,
        id: EntityId,
        msg: &Message,
    ) -> (Option<Delivery>, Flow) {
        if !self.can_pause() {
            return (self.deliver_to(state, id, msg), Flow::Done);
        }
        let Some(slot) = state.instances.get_mut(&id) else {
            return (None, Flow::Done);
        };
        let Some(mut instance) = slot.instance.take() else {
            return (None, Flow::Done);
        };
        let path = slot.path.clone();
        let started = Instant::now();
        let previous = state.current_entity.replace(id);
        let result = instance.deliver_message_debuggable(&mut self.vm, msg, state);
        state.current_entity = previous;
        let delivery = match &result {
            Ok(CallOutcome::Done(d)) => *d,
            Ok(CallOutcome::Paused) | Err(_) => Delivery::Delivered,
        };
        if delivery != Delivery::Delivered {
            // Nothing ran.
            if let Some(slot) = state.instances.get_mut(&id) {
                slot.instance = Some(instance);
            }
            return (Some(delivery), Flow::Done);
        }
        let flow = self.settle(
            state,
            id,
            path,
            instance,
            started.elapsed(),
            result.map(|o| match o {
                CallOutcome::Done(_) => CallOutcome::Done(()),
                CallOutcome::Paused => CallOutcome::Paused,
            }),
        );
        (Some(Delivery::Delivered), flow)
    }

    /// Continues the paused hook (see [`Resume`]). Returns
    /// [`Flow::Paused`] if it paused again. Without a paused hook this does
    /// nothing.
    pub(crate) fn resume(&mut self, state: &mut GameState, how: Resume) -> Flow {
        let Some(p) = self.paused.as_ref() else {
            return Flow::Done;
        };
        // The slot must still wait for this instance: the entity may have
        // been destroyed or given another script while it was paused.
        let waiting = state
            .instances
            .get(&p.id)
            .is_some_and(|s| s.path == p.path && s.instance.is_none());
        if !waiting {
            self.abandon_pause(state, "its entity's script went away");
            return Flow::Done;
        }
        let Some(PausedCall { id, path, elapsed }) = self.paused.take() else {
            return Flow::Done;
        };
        let Some((_, mut instance)) = state.parked.take() else {
            // Unreachable by construction (both are set together); never
            // leave the VM suspended without its instance.
            self.vm.abandon_paused();
            return Flow::Done;
        };
        let started = Instant::now();
        let previous = state.current_entity.replace(id);
        let result = instance.resume(&mut self.vm, state, how);
        state.current_entity = previous;
        self.settle(
            state,
            id,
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
    fn settle(
        &mut self,
        state: &mut GameState,
        id: EntityId,
        path: String,
        instance: Instance<GameState>,
        elapsed: Duration,
        result: Result<CallOutcome<()>, spark::RuntimeError>,
    ) -> Flow {
        // Output and messages produced before a pause are delivered now.
        self.flush_prints(state, &path);
        match result {
            Ok(CallOutcome::Paused) => {
                state.parked = Some((id, instance));
                self.paused = Some(PausedCall { id, path, elapsed });
                Flow::Paused
            }
            other => {
                self.record(&path, elapsed);
                if let Err(e) = other {
                    self.report(state, id, &path, &e);
                }
                restore(state, id, &path, instance);
                Flow::Done
            }
        }
    }

    /// The paused call: entity, script, reason and stack.
    pub fn pause_info(&self, state: &GameState) -> Option<DebugPause> {
        let p = self.paused.as_ref()?;
        let (_, instance) = state.parked.as_ref()?;
        let (reason, error) = match self.vm.pause_reason() {
            Some(PauseReason::Breakpoint) => ("breakpoint", None),
            Some(PauseReason::Step) => ("step", None),
            Some(PauseReason::Requested) => ("pause", None),
            Some(PauseReason::Error(e)) => ("error", Some(e.message.clone())),
            Some(PauseReason::Warning(e)) => ("warning", Some(e.message.clone())),
            None => ("pause", None),
        };
        let frames = instance
            .paused_stack(&self.vm)
            .into_iter()
            .map(|f| DebugFrame {
                function: f.function,
                path: f.path,
                line: f.line,
                col: f.col,
            })
            .collect();
        Some(DebugPause {
            entity: p.id.0,
            entity_name: state.world.name(p.id),
            script: p.path.clone(),
            reason: reason.to_string(),
            error,
            frames,
        })
    }

    /// Locals of frame `frame` (0 = innermost) of the paused call, and the
    /// script's variables.
    ///
    /// # Errors
    /// Fails when nothing is paused or the frame does not exist.
    pub fn debug_scopes(&self, state: &GameState, frame: usize) -> Result<DebugScopes, String> {
        let instance = self.paused_instance(state)?;
        let locals = instance
            .paused_locals(&self.vm, frame)
            .ok_or_else(|| format!("the paused call has no frame {frame}"))?;
        Ok(DebugScopes {
            frame,
            locals: locals.iter().map(DebugVar::from).collect(),
            globals: instance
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
        self.paused_instance(state)?;
        // The getters take the whole state; the paused instance is set
        // aside meanwhile and always put back.
        let Some((id, instance)) = state.parked.take() else {
            return Err("no script is paused".to_string());
        };
        let registry = &self.registry;
        let result = instance.eval_watch_with(&self.vm, Some(frame), expr, &mut |v, name| {
            registry.read_property(state, v, name)
        });
        state.parked = Some((id, instance));
        Ok(VarNode::build(expr.trim(), None, &result?).into())
    }

    fn paused_instance<'a>(&self, state: &'a GameState) -> Result<&'a Instance<GameState>, String> {
        match (&self.paused, &state.parked) {
            (Some(_), Some((_, instance))) => Ok(instance),
            _ => Err("no script is paused".to_string()),
        }
    }
}

/// Puts a finished or abandoned call's instance back into its entity's slot
/// if the slot still waits for it (same script, no instance). Otherwise the
/// instance is dropped: its entity went away or runs something else now.
fn restore(state: &mut GameState, id: EntityId, path: &str, instance: Instance<GameState>) {
    match state.instances.get_mut(&id) {
        Some(slot) if slot.path == path && slot.instance.is_none() => {
            slot.instance = Some(instance);
        }
        _ => log::debug!("dropped the instance of {path} for entity {id}: its slot changed"),
    }
}
