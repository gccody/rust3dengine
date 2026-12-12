//! The frame's coroutine pass and the tools' view of coroutines.
//!
//! Spark coroutines (`start(f)`, `wait(1.5)`, see [`spark::coroutine`])
//! live in their script instance; the engine decides when they run. Once a
//! frame, right after `on_update` (where Unity resumes `yield return null`
//! and `WaitForSeconds`), the simulation runs a *coroutine pass*:
//!
//! 1. [`ScriptRuntime::begin_coroutine_pass`] counts the frame's time off
//!    every waiting coroutine of entities that are alive and active in the
//!    hierarchy, and lists their script slots in ascending entity id, then
//!    script list order. Coroutines of inactive entities are frozen: their
//!    timers do not run while the entity is switched off.
//! 2. [`ScriptRuntime::resume_coroutine`] resumes the slots' due
//!    coroutines one at a time, in start order, each as its own frame step
//!    so the debugger can pause inside one and the signals it emits are
//!    delivered right after it, like after any hook.
//!
//! Cancellation needs no bookkeeping: coroutines are part of their
//! instance, so destroying the entity or removing the script drops them.
//! Scripts that never use coroutines are skipped by a field check, so
//! games without coroutines pay one map walk per frame.

use std::time::Instant;

use ember_core::EntityId;
use serde::Serialize;
use spark::{CallOutcome, CoOutcome, Wait};

use super::{Flow, ScriptRuntime};
use crate::state::GameState;

/// One coroutine of a running script, for the debugger and RPC
/// (`debug.coroutines`).
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct CoroutineEntry {
    /// Entity whose script runs it.
    pub entity: u64,
    /// The entity's name.
    pub entity_name: String,
    /// The script that started it.
    pub script: String,
    /// Its handle id (what `start` returned).
    pub id: i64,
    /// The function it was started with.
    pub function: String,
    /// The function it is suspended in (differs from `function` when it
    /// waits inside a call).
    pub at_function: String,
    /// Script of `at_function`.
    pub path: String,
    /// Line it is suspended at (0 before it first runs).
    pub line: u32,
    /// What it waits for, as text (`wait 0.75 s`, `next frame`,
    /// ``signal `opened` of entity 3``, `starting`).
    pub wait: String,
    /// Kind of wait: `start`, `seconds`, `realtime`, `frames` or `signal`.
    pub kind: &'static str,
    /// It is running now (paused in the debugger).
    pub running: bool,
}

/// The `kind` of a [`CoroutineEntry`].
fn wait_kind(w: &Wait) -> &'static str {
    match w {
        Wait::Start => "start",
        Wait::Seconds(_) => "seconds",
        Wait::Realtime(_) => "realtime",
        Wait::Frames(_) => "frames",
        Wait::Signal { .. } => "signal",
    }
}

impl ScriptRuntime {
    /// Tells the VM a frame began (see [`spark::Vm::begin_frame`]): waits
    /// that begin in this frame's hooks before its coroutine pass start
    /// counting in the next frame.
    pub(crate) fn begin_frame(&mut self) {
        self.vm.begin_frame();
    }

    /// Begins the frame's coroutine pass (see the module docs): advances
    /// the coroutines of alive, active entities by the frame's game time
    /// and real time and returns the `(entity, slot serial)` pairs that
    /// have coroutines, in order.
    pub(crate) fn begin_coroutine_pass(&mut self, state: &mut GameState) -> Vec<(EntityId, u64)> {
        let dt = state.time.delta;
        let unscaled = state.time.unscaled_delta;
        let mut hosts = Vec::new();
        let candidates: Vec<EntityId> = state
            .instances
            .iter()
            .filter(|(_, slots)| {
                slots.iter().any(|s| {
                    s.instance
                        .as_ref()
                        .is_some_and(spark::Instance::has_coroutines)
                })
            })
            .map(|(&id, _)| id)
            .collect();
        for id in candidates {
            if !state.is_alive(id) || !state.world.is_active(id) {
                continue;
            }
            let Some(slots) = state.instances.get_mut(&id) else {
                continue;
            };
            for slot in slots {
                if let Some(instance) = slot.instance.as_mut()
                    && instance.has_coroutines()
                {
                    instance.advance_coroutines(&self.vm, dt, unscaled);
                    hosts.push((id, slot.serial));
                }
            }
        }
        hosts
    }

    /// Resumes the next due coroutine of one script slot (see the module
    /// docs). `None` when the slot has none left in this pass (or its
    /// entity was destroyed or deactivated meanwhile: the rest wait for
    /// the next pass); otherwise whether it paused in the debugger.
    pub(crate) fn resume_coroutine(
        &mut self,
        state: &mut GameState,
        id: EntityId,
        serial: u64,
    ) -> Option<Flow> {
        let gone = !state.is_alive(id) || !state.world.is_active(id);
        let slot = state.slot_mut(id, serial)?;
        let mut instance = slot.instance.take()?;
        if gone {
            slot.instance = Some(instance);
            return None;
        }
        let path = slot.path.clone();
        let scope = self.profile_scope(&path, "coroutine", id);
        let started = Instant::now();
        let previous = state.current_entity.replace(id);
        let result = if self.can_pause() {
            instance.resume_next_coroutine_debuggable(&mut self.vm, state)
        } else {
            instance
                .resume_next_coroutine(&mut self.vm, state)
                .map(|r| r.map(CallOutcome::Done))
        };
        state.current_entity = previous;
        self.profile_end(scope);
        let Some(result) = result else {
            // Nothing (left) to run: nothing ran.
            if let Some(slot) = state.slot_mut(id, serial) {
                slot.instance = Some(instance);
            }
            return None;
        };
        let result = result.map(|o| match o {
            CallOutcome::Done(CoOutcome::Waiting(_) | CoOutcome::Finished) => CallOutcome::Done(()),
            CallOutcome::Paused => CallOutcome::Paused,
        });
        let flow = self.settle(
            state,
            (id, serial),
            path,
            instance,
            started.elapsed(),
            result,
        );
        Some(self.apply_rules(state, flow))
    }

    /// Wakes the coroutines waiting (`wait_signal`) for `signal` of the
    /// script `script` on `source`. Only instances of scripts that wait for
    /// signals are visited.
    pub(crate) fn wake_signal_waiters(
        state: &mut GameState,
        source: EntityId,
        script: &str,
        signal: &str,
    ) {
        if !state.signal_waits {
            return;
        }
        for slots in state.instances.values_mut() {
            for slot in slots {
                if let Some(instance) = slot.instance.as_mut()
                    && instance.waits_for_signals()
                {
                    instance.signal_emitted(source.0, script, signal);
                }
            }
        }
        // The instance paused in the debugger is out of its slot.
        if let Some((_, _, instance)) = state.parked.as_mut()
            && instance.waits_for_signals()
        {
            instance.signal_emitted(source.0, script, signal);
        }
    }

    /// The coroutines of entity `id`'s scripts (every entity's when
    /// `None`), in entity, script and start order, for the debugger.
    pub fn coroutines(&self, state: &GameState, id: Option<EntityId>) -> Vec<CoroutineEntry> {
        let mut out = Vec::new();
        let mut add = |eid: EntityId, script: &str, instance: &spark::Instance<GameState>| {
            for c in instance.coroutines() {
                out.push(CoroutineEntry {
                    entity: eid.0,
                    entity_name: state.world.name(eid),
                    script: script.to_string(),
                    id: c.id,
                    function: c.function,
                    at_function: c.at_function,
                    path: c.path,
                    line: c.line,
                    wait: c.wait.to_string(),
                    kind: wait_kind(&c.wait),
                    running: c.running,
                });
            }
        };
        let parked = state.parked.as_ref();
        for (&eid, slots) in &state.instances {
            if id.is_some_and(|id| id != eid) {
                continue;
            }
            for slot in slots {
                let instance = slot.instance.as_ref().or_else(|| {
                    parked
                        .filter(|(p, s, _)| *p == eid && *s == slot.serial)
                        .map(|(_, _, i)| i)
                });
                if let Some(instance) = instance {
                    add(eid, &slot.path, instance);
                }
            }
        }
        out
    }
}
