//! The frame as a resumable sequence of steps.
//!
//! A script can pause in the debugger in the middle of any hook (see
//! [`crate::scripts::Flow`]). The editor must keep drawing while it is
//! paused, so the frame cannot wait for it: it has to stop right after the
//! paused hook and continue later from exactly that point, with everything
//! the rest of the frame still had to do. Writing the frame as straight-line
//! code would keep that "rest of the frame" on the Rust stack, so instead
//! the frame is a queue of [`Step`]s. Each step does a piece of engine work
//! or dispatches **one** hook, after queueing its own continuation (the next
//! hook of the same phase, the post-processing of the call). When a hook
//! pauses, the queue simply stops being drained; [`Simulation::debug_resume`]
//! finishes the hook and drains the rest.
//!
//! Without a debugger nothing ever pauses and the queue is drained in one
//! go, in exactly the order of the original straight-line frame (Unity-like:
//! UI events, fixed steps with physics callbacks, `on_update`, lifecycle,
//! messages, animation, `on_late_update`, lifecycle, audio and UI drawing,
//! scene switches).
//!
//! [`Simulation::debug_resume`]: super::Simulation::debug_resume

use std::collections::BTreeSet;

use ember_core::{AudioSource, EntityId, Script, world::Uid};
use spark::{Message, MessageTarget, Value};

use super::{MAX_LIFECYCLE_PASSES, Simulation};
use crate::bindings_audio;
use crate::messages::{MAX_DELIVERIES_PER_FRAME, MAX_MESSAGES_PER_FRAME};
use crate::scripts::{Flow, Hook};
use crate::ui::UiEvent;

/// Which entities a queued hook call still runs on when its turn comes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Check {
    /// Alive entities.
    Alive,
    /// Alive entities that are active in the hierarchy.
    AliveActive,
}

/// One queued hook call.
#[derive(Clone, Debug)]
pub(super) struct Call {
    pub(super) id: EntityId,
    pub(super) hook: Hook,
    pub(super) args: Vec<Value>,
}

/// A piece of the frame.
#[derive(Debug)]
pub(super) enum Step {
    /// `start()` before its lifecycle pass.
    StartBegin,
    /// Time, input and UI input at the top of a frame.
    FrameBegin { real_dt: f64 },
    /// Delivers the frame's UI events from `next` on.
    UiEvents { events: Vec<UiEvent>, next: usize },
    /// Runs the fixed steps the elapsed time calls for.
    FixedSteps,
    /// Start of one fixed step.
    FixedBegin,
    /// Moves the nav agents and queues `on_destination_reached`.
    Navigation { dt: f64 },
    /// Physics step, write-back and the physics callbacks.
    Physics { dt: f64 },
    /// End of one fixed step.
    FixedEnd,
    /// Interpolation before `on_update`.
    PreUpdate,
    /// Queues `hook` on every instance (ascending ids).
    CallAll { hook: Hook, args: Vec<Value> },
    /// Runs queued hook calls from `next` on.
    Calls {
        calls: Vec<Call>,
        next: usize,
        check: Check,
    },
    /// One pass of the lifecycle (instances, `on_start`, destruction).
    Lifecycle(Box<Lifecycle>),
    /// Delivers queued messages.
    Messages(Box<MessagePump>),
    /// Advances the animators and queues `on_animation_event`.
    Animation { dt: f64 },
    /// The end of `start()`: refreshes the cached global transforms (so
    /// whatever `on_start` moved is seen by rendering, picking and queries
    /// before the first frame) and syncs audio.
    StartEnd,
    /// Transforms, audio, UI drawing and scene switches at the end of a
    /// frame.
    FrameEnd { real_dt: f64 },
    /// Drops an instance after its `on_destroy` ran.
    RemoveInstance { id: EntityId, forget: bool },
    /// Logs an engine message at this point of the frame.
    Info(String),
}

impl Step {
    /// The profiler scope this step is timed under (see
    /// [`ember_core::profiler`]); every hook call counts as `scripts`.
    fn profile_name(&self) -> &'static str {
        match self {
            Self::StartBegin => "sim: start",
            Self::FrameBegin { .. } => "sim: frame begin",
            Self::UiEvents { .. } => "sim: ui events",
            Self::FixedSteps | Self::FixedBegin | Self::FixedEnd => "sim: fixed step",
            Self::Navigation { .. } => "sim: navigation",
            Self::Physics { .. } => "sim: physics",
            Self::PreUpdate => "sim: interpolation",
            Self::CallAll { .. } | Self::Calls { .. } => "scripts",
            Self::Lifecycle(_) | Self::RemoveInstance { .. } => "sim: lifecycle",
            Self::Messages(_) => "sim: messages",
            Self::Animation { .. } => "sim: animation",
            Self::StartEnd => "sim: start end",
            Self::FrameEnd { .. } => "sim: frame end",
            Self::Info(_) => "sim: log",
        }
    }
}

/// Cursor of one lifecycle pass (see `Simulation::process_lifecycle` in the
/// module docs of [`super`]).
#[derive(Debug)]
pub(super) struct Lifecycle {
    pass: usize,
    changed: bool,
    phase: LcPhase,
}

#[derive(Debug)]
enum LcPhase {
    /// Collect the scripted entities.
    Scan,
    /// `on_destroy` for instances whose script component went away.
    Stale {
        ids: Vec<EntityId>,
        next: usize,
        scripted: Vec<(EntityId, Script)>,
    },
    /// Swapped scripts and new instances.
    Scripted {
        scripted: Vec<(EntityId, Script)>,
        next: usize,
    },
    /// `on_start` for instances that have not started.
    Start {
        ids: Option<Vec<EntityId>>,
        next: usize,
    },
    /// `on_destroy` for destroyed entities, then despawning.
    Destroy {
        doomed: Option<Vec<EntityId>>,
        next: usize,
    },
}

impl Lifecycle {
    pub(super) fn new() -> Box<Self> {
        Box::new(Self {
            pass: 0,
            changed: false,
            phase: LcPhase::Scan,
        })
    }
}

/// Cursor of the message delivery phase (see [`crate::messages`]).
#[derive(Debug, Default)]
pub(super) struct MessagePump {
    processed: usize,
    deliveries: usize,
    /// A broadcast being delivered: the message, its receivers and the next
    /// receiver.
    broadcast: Option<(Message, Vec<EntityId>, usize)>,
}

impl Simulation {
    /// Queues steps in front of the queue, keeping their order.
    pub(super) fn push_front(&mut self, steps: impl IntoIterator<Item = Step>) {
        let steps: Vec<Step> = steps.into_iter().collect();
        for s in steps.into_iter().rev() {
            self.steps.push_front(s);
        }
    }

    /// Drains the step queue until it is empty or a hook pauses.
    pub(super) fn run_steps(&mut self) -> Flow {
        while let Some(step) = self.steps.pop_front() {
            if self.exec(step) == Flow::Paused {
                return Flow::Paused;
            }
        }
        Flow::Done
    }

    /// Runs `steps` to completion now, outside (and without disturbing) a
    /// frame that may be paused in the debugger. Nothing pauses.
    pub(super) fn run_nested(&mut self, steps: Vec<Step>) {
        let saved = std::mem::take(&mut self.steps);
        let allow = self.scripts.set_allow_pause(false);
        self.push_front(steps);
        let _ = self.run_steps();
        self.scripts.set_allow_pause(allow);
        self.steps = saved;
    }

    /// Dispatches one hook through the debugger-aware path.
    fn hook(&mut self, id: EntityId, hook: Hook, args: &[Value]) -> Flow {
        self.scripts
            .call_debuggable(&mut self.state, id, hook, args)
    }

    #[allow(clippy::too_many_lines)]
    fn exec(&mut self, step: Step) -> Flow {
        let _scope = ember_core::profiler::scope(step.profile_name());
        match step {
            Step::StartBegin => {
                self.state.world.update_global_transforms();
                self.state.physics.sync_from_world(&self.state.world);
                crate::navigation::start(&mut self.state);
                Flow::Done
            }
            Step::FrameBegin { real_dt } => {
                self.begin_frame_drawing();
                self.state.rumble_requests.clear();
                self.state.time.advance(real_dt);
                self.state.input.set_fixed_context(false);
                // UI input first: clicks on UI are captured before gameplay (scripts and
                // input actions) sees them, and the `on_ui_*` hooks run before this
                // frame's updates.
                crate::ui::begin_frame(&mut self.state);
                let unscaled = self.state.time.unscaled_delta;
                self.update_actions(unscaled);
                if !self.state.ui_system.events().is_empty() {
                    let events = self.state.ui_system.events().to_vec();
                    self.push_front([
                        Step::UiEvents { events, next: 0 },
                        Step::Lifecycle(Lifecycle::new()),
                    ]);
                }
                Flow::Done
            }
            Step::UiEvents { events, next } => self.ui_event(events, next),
            Step::FixedSteps => {
                let steps = self.stepper.advance(self.state.time.delta);
                if steps == 0 && self.state.time.time_scale <= 0.0 {
                    // Gameplay time is stopped: edges belong to whatever runs in
                    // `on_update` (a pause menu), not to the next fixed step, and
                    // keys held now are not gameplay presses when time resumes.
                    self.state.input.end_fixed_step();
                    self.state.input.set_fixed_context(true);
                    let state = &mut self.state;
                    match state.ui_system.unconsumed_input(&state.input) {
                        Some(view) => state.actions.settle(&view),
                        None => state.actions.settle(&state.input),
                    }
                    self.state.input.set_fixed_context(false);
                }
                self.push_front((0..steps).map(|_| Step::FixedBegin));
                Flow::Done
            }
            Step::FixedBegin => {
                let fixed = self.stepper.step();
                self.state.fixed_hooks_started = Some(std::time::Instant::now());
                // Everything in a fixed step reads the fixed-step input layer.
                self.state.input.set_fixed_context(true);
                self.update_actions(fixed);
                self.push_front([
                    Step::CallAll {
                        hook: Hook::FixedUpdate,
                        args: vec![Value::Float(fixed)],
                    },
                    Step::Navigation { dt: fixed },
                    Step::Physics { dt: fixed },
                    Step::FixedEnd,
                ]);
                Flow::Done
            }
            Step::Navigation { dt } => {
                // Navigation directly follows the fixed hooks.
                if let Some(started) = self.state.fixed_hooks_started.take() {
                    self.state.fixed_hooks_seconds = started.elapsed().as_secs_f64();
                }
                let calls = crate::navigation::fixed_update(&mut self.state, dt)
                    .into_iter()
                    .map(|id| Call {
                        id,
                        hook: Hook::DestinationReached,
                        args: Vec::new(),
                    })
                    .collect();
                self.push_front([Step::Calls {
                    calls,
                    next: 0,
                    check: Check::Alive,
                }]);
                Flow::Done
            }
            Step::Physics { dt } => {
                let calls = self.physics_step(dt);
                self.push_front([Step::Calls {
                    calls,
                    next: 0,
                    check: Check::AliveActive,
                }]);
                Flow::Done
            }
            Step::FixedEnd => {
                self.state.input.end_fixed_step();
                self.state.input.set_fixed_context(false);
                Flow::Done
            }
            Step::PreUpdate => {
                self.state.time.fixed_alpha = self.stepper.alpha().clamp(0.0, 1.0);
                // Render poses between the last two steps; scripts can read them
                // (`render_position`) in `on_update`, e.g. for follow cameras.
                self.state.world.update_global_transforms();
                self.state.physics.update_interpolation(
                    &mut self.state.world,
                    self.state.time.fixed_alpha as f32,
                );
                let dt = self.state.time.delta;
                self.push_front([
                    Step::CallAll {
                        hook: Hook::Update,
                        args: vec![Value::Float(dt)],
                    },
                    Step::Lifecycle(Lifecycle::new()),
                    // Messages are delivered after the lifecycle pass (new entities
                    // have run `on_start`, destroyed ones are gone); handlers may
                    // spawn or destroy entities, which a second pass takes care of.
                    Step::Messages(Box::default()),
                    Step::Animation { dt },
                    Step::CallAll {
                        hook: Hook::LateUpdate,
                        args: vec![Value::Float(dt)],
                    },
                    Step::Lifecycle(Lifecycle::new()),
                ]);
                Flow::Done
            }
            Step::CallAll { hook, args } => {
                let calls = self
                    .state
                    .instances
                    .keys()
                    .map(|&id| Call {
                        id,
                        hook,
                        args: args.clone(),
                    })
                    .collect();
                self.push_front([Step::Calls {
                    calls,
                    next: 0,
                    check: Check::AliveActive,
                }]);
                Flow::Done
            }
            Step::Calls { calls, next, check } => self.next_call(calls, next, check),
            Step::Lifecycle(lc) => self.lifecycle(lc),
            Step::Messages(pump) => self.messages(pump),
            Step::Animation { dt } => {
                // After `on_update`, before global transforms are refreshed; the
                // animation events the animators crossed go to `on_animation_event`.
                let calls = crate::animation::update(&mut self.state, dt)
                    .into_iter()
                    .map(|(id, name)| Call {
                        id,
                        hook: Hook::AnimationEvent,
                        args: vec![Value::str(&name)],
                    })
                    .collect();
                self.push_front([Step::Calls {
                    calls,
                    next: 0,
                    check: Check::AliveActive,
                }]);
                Flow::Done
            }
            Step::StartEnd => {
                self.state.world.update_global_transforms();
                self.sync_audio(0.0);
                Flow::Done
            }
            Step::FrameEnd { real_dt } => {
                self.frame_end(real_dt);
                Flow::Done
            }
            Step::Info(message) => {
                self.state.log.info("engine", message);
                Flow::Done
            }
            Step::RemoveInstance { id, forget } => {
                self.state.instances.remove(&id);
                if forget {
                    self.scripts.forget(id);
                }
                Flow::Done
            }
        }
    }

    /// Runs `calls[next]` (if its entity still qualifies) after queueing
    /// the rest.
    fn next_call(&mut self, mut calls: Vec<Call>, next: usize, check: Check) -> Flow {
        let Some(call) = calls.get_mut(next) else {
            return Flow::Done;
        };
        let id = call.id;
        let hook = call.hook;
        let args = std::mem::take(&mut call.args);
        let more = next + 1 < calls.len();
        if more {
            self.steps.push_front(Step::Calls {
                calls,
                next: next + 1,
                check,
            });
        }
        let runs = match check {
            Check::Alive => self.state.is_alive(id),
            // Activity is checked right before each call, so an entity
            // deactivated by an earlier script this frame is skipped too.
            Check::AliveActive => self.state.is_alive(id) && self.state.world.is_active(id),
        };
        if runs {
            self.hook(id, hook, &args)
        } else {
            Flow::Done
        }
    }

    /// Delivers `events[next]` to the element's own script if it defines
    /// the hook, otherwise to the nearest ancestor whose script does.
    fn ui_event(&mut self, events: Vec<UiEvent>, next: usize) -> Flow {
        let Some(ev) = events.get(next).cloned() else {
            return Flow::Done;
        };
        if next + 1 < events.len() {
            self.steps.push_front(Step::UiEvents {
                events,
                next: next + 1,
            });
        }
        let (hook, args) = match &ev {
            UiEvent::Click(e) => (Hook::UiClick, vec![Value::Entity(e.0)]),
            UiEvent::Hover(e, on) => (Hook::UiHover, vec![Value::Entity(e.0), Value::Bool(*on)]),
            UiEvent::ValueChanged(e, v) => (
                Hook::UiValueChanged,
                vec![Value::Entity(e.0), Value::Float(f64::from(*v))],
            ),
            UiEvent::TextChanged(e, t) => {
                (Hook::UiTextChanged, vec![Value::Entity(e.0), Value::str(t)])
            }
            UiEvent::Submit(e, t) => (Hook::UiSubmit, vec![Value::Entity(e.0), Value::str(t)]),
            UiEvent::Focus(e, on) => (Hook::UiFocus, vec![Value::Entity(e.0), Value::Bool(*on)]),
            UiEvent::Cancel(e) => (Hook::UiCancel, vec![Value::Entity(e.0)]),
            UiEvent::SelectionChanged(e, i, t) => (
                Hook::UiSelectionChanged,
                vec![Value::Entity(e.0), Value::Int(i64::from(*i)), Value::str(t)],
            ),
        };
        let mut target = Some(ev.entity());
        let mut depth = 0;
        while let Some(t) = target {
            if depth > 256 || !self.state.is_alive(t) {
                break;
            }
            if self.scripts.has_hook(&self.state, t, hook) {
                return self.hook(t, hook, &args);
            }
            target = self.state.world.parent(t);
            depth += 1;
        }
        Flow::Done
    }

    /// One step of the lifecycle pass `lc`: creates instances for new
    /// scripts, runs `on_start`, destroys pending entities (running
    /// `on_destroy`) and drops instances whose script was removed. Passes
    /// repeat (entities spawned by `on_start` start in the same frame) until
    /// nothing changes, at most [`MAX_LIFECYCLE_PASSES`] times.
    #[allow(clippy::too_many_lines)]
    fn lifecycle(&mut self, mut lc: Box<Lifecycle>) -> Flow {
        loop {
            match std::mem::replace(&mut lc.phase, LcPhase::Scan) {
                LcPhase::Scan => {
                    lc.changed = false;
                    // Script components added, removed or swapped.
                    let scripted: Vec<(EntityId, Script)> = {
                        let mut v: Vec<(EntityId, Script)> = self
                            .state
                            .world
                            .ecs()
                            .query::<(&Uid, &Script)>()
                            .iter()
                            .filter(|(_, s)| !s.disabled && !s.path.is_empty())
                            .map(|(u, s)| (u.0, s.clone()))
                            .collect();
                        v.sort_by_key(|(id, _)| *id);
                        v
                    };
                    let wanted: BTreeSet<EntityId> = scripted.iter().map(|(id, _)| *id).collect();
                    let ids: Vec<EntityId> = self
                        .state
                        .instances
                        .keys()
                        .filter(|id| !wanted.contains(id))
                        .copied()
                        .collect();
                    lc.phase = LcPhase::Stale {
                        ids,
                        next: 0,
                        scripted,
                    };
                }
                LcPhase::Stale {
                    ids,
                    next,
                    scripted,
                } => {
                    let Some(&id) = ids.get(next) else {
                        lc.phase = LcPhase::Scripted { scripted, next: 0 };
                        continue;
                    };
                    lc.phase = LcPhase::Stale {
                        ids,
                        next: next + 1,
                        scripted,
                    };
                    self.push_front([
                        Step::RemoveInstance { id, forget: true },
                        Step::Lifecycle(lc),
                    ]);
                    return self.hook(id, Hook::Destroy, &[]);
                }
                LcPhase::Scripted { scripted, next } => {
                    let Some((id, script)) = scripted.get(next).cloned() else {
                        lc.phase = LcPhase::Start { ids: None, next: 0 };
                        continue;
                    };
                    let swap = self
                        .state
                        .instances
                        .get(&id)
                        .is_some_and(|slot| slot.path != script.path);
                    if swap {
                        // Destroy the old instance, then look at this entity again
                        // (it has no instance any more).
                        lc.phase = LcPhase::Scripted { scripted, next };
                        self.push_front([
                            Step::RemoveInstance { id, forget: false },
                            Step::Lifecycle(lc),
                        ]);
                        return self.hook(id, Hook::Destroy, &[]);
                    }
                    if !self.state.instances.contains_key(&id)
                        && !self.state.pending_destroy.contains(&id)
                        && self.state.world.is_active(id)
                    {
                        self.scripts.instantiate(&mut self.state, id, &script);
                        lc.changed = true;
                    }
                    lc.phase = LcPhase::Scripted {
                        scripted,
                        next: next + 1,
                    };
                }
                LcPhase::Start { ids, next } => {
                    let ids = ids.unwrap_or_else(|| {
                        self.state
                            .instances
                            .iter()
                            .filter(|(id, s)| !s.started && self.state.world.is_active(**id))
                            .map(|(id, _)| *id)
                            .collect()
                    });
                    let Some(&id) = ids.get(next) else {
                        self.lifecycle_audio();
                        lc.phase = LcPhase::Destroy {
                            doomed: None,
                            next: 0,
                        };
                        continue;
                    };
                    lc.phase = LcPhase::Start {
                        ids: Some(ids),
                        next: next + 1,
                    };
                    // An earlier `on_start` of this pass may have deactivated it
                    // (a manager hiding its panels): it starts when it is first
                    // active instead.
                    if !self.state.is_alive(id) || !self.state.world.is_active(id) {
                        continue;
                    }
                    if let Some(slot) = self.state.instances.get_mut(&id) {
                        slot.started = true;
                    }
                    lc.changed = true;
                    self.steps.push_front(Step::Lifecycle(lc));
                    return self.hook(id, Hook::Start, &[]);
                }
                LcPhase::Destroy { doomed, next } => {
                    let doomed = match doomed {
                        Some(d) => d,
                        None if self.state.pending_destroy.is_empty() => {
                            return self.end_pass(&lc);
                        }
                        None => {
                            lc.changed = true;
                            let roots: Vec<EntityId> =
                                std::mem::take(&mut self.state.pending_destroy)
                                    .into_iter()
                                    .collect();
                            let mut doomed: Vec<EntityId> = Vec::new();
                            for r in roots {
                                if self.state.world.contains(r) {
                                    doomed.push(r);
                                    doomed.extend(self.state.world.descendants(r));
                                }
                            }
                            doomed.sort_unstable();
                            doomed.dedup();
                            doomed
                        }
                    };
                    let Some(&id) = doomed.get(next) else {
                        for &id in &doomed {
                            self.state.instances.remove(&id);
                            self.scripts.forget(id);
                            bindings_audio::release_entity_voices(&mut self.state, id);
                            self.audio_started.remove(&id);
                            let _ = self.state.world.despawn_one(id);
                        }
                        return self.end_pass(&lc);
                    };
                    lc.phase = LcPhase::Destroy {
                        doomed: Some(doomed),
                        next: next + 1,
                    };
                    self.steps.push_front(Step::Lifecycle(lc));
                    return self.hook(id, Hook::Destroy, &[]);
                }
            }
        }
    }

    /// `play_on_start` audio for new entities (part of a lifecycle pass).
    fn lifecycle_audio(&mut self) {
        let audio: Vec<(EntityId, AudioSource)> = self
            .state
            .world
            .ecs()
            .query::<(&Uid, &AudioSource)>()
            .iter()
            .filter(|(u, a)| a.play_on_start && !self.audio_started.contains(&u.0))
            .map(|(u, a)| (u.0, a.clone()))
            .filter(|(id, _)| self.state.world.is_active(*id))
            .collect();
        for (id, source) in audio {
            self.audio_started.insert(id);
            self.play_source(id, &source);
        }
    }

    /// Ends a lifecycle pass: another one follows if this one changed
    /// anything.
    fn end_pass(&mut self, lc: &Lifecycle) -> Flow {
        if !lc.changed {
            return Flow::Done;
        }
        if lc.pass + 1 < MAX_LIFECYCLE_PASSES {
            self.steps.push_front(Step::Lifecycle(Box::new(Lifecycle {
                pass: lc.pass + 1,
                changed: false,
                phase: LcPhase::Scan,
            })));
        } else {
            self.state.log.warn(
                "engine",
                "lifecycle did not settle (scripts keep spawning entities in on_start)",
            );
        }
        Flow::Done
    }

    /// Delivers the next queued message (see [`crate::messages`]): budgets,
    /// dead receivers, broadcasts. A lifecycle pass follows if any handler
    /// ran.
    fn messages(&mut self, mut pump: Box<MessagePump>) -> Flow {
        if pump.processed == 0 && pump.broadcast.is_none() {
            if self.state.messages.is_empty() {
                return Flow::Done;
            }
            self.state.message_queue_overflowed = false;
        }
        loop {
            if let Some((msg, targets, next)) = pump.broadcast.take() {
                let Some(&id) = targets.get(next) else {
                    continue;
                };
                if pump.deliveries >= MAX_DELIVERIES_PER_FRAME {
                    // Cut off: the remaining receivers miss it.
                    self.state.message_stats.dropped_budget += 1;
                    self.state.log.warn(
                        "engine",
                        format!(
                            "message budget exceeded: a broadcast reached only some receivers (at most {MAX_DELIVERIES_PER_FRAME} deliveries per frame)"
                        ),
                    );
                    continue;
                }
                // Broadcasts skip inactive entities (see `crate::messages`).
                if !self.state.is_alive(id) || !self.state.world.is_active(id) {
                    pump.broadcast = Some((msg, targets, next + 1));
                    continue;
                }
                let (delivery, flow) = self.scripts.deliver_debuggable(&mut self.state, id, &msg);
                if delivery == Some(spark::Delivery::Delivered) {
                    pump.deliveries += 1;
                }
                pump.broadcast = Some((msg, targets, next + 1));
                if flow == Flow::Paused {
                    self.steps.push_front(Step::Messages(pump));
                    return Flow::Paused;
                }
                continue;
            }
            let Some(msg) = self.state.messages.pop_front() else {
                break;
            };
            if pump.processed >= MAX_MESSAGES_PER_FRAME
                || pump.deliveries >= MAX_DELIVERIES_PER_FRAME
            {
                let dropped = 1 + self.state.messages.len();
                self.state.messages.clear();
                self.state.message_stats.dropped_budget += dropped as u64;
                self.state.log.warn(
                    "engine",
                    format!(
                        "message budget exceeded: {dropped} message(s) dropped this frame (at most {MAX_MESSAGES_PER_FRAME} messages and {MAX_DELIVERIES_PER_FRAME} deliveries per frame)"
                    ),
                );
                break;
            }
            pump.processed += 1;
            match msg.target {
                MessageTarget::Entity(raw) => {
                    let id = EntityId(raw);
                    if !self.state.is_alive(id) {
                        self.state.message_stats.dropped_dead += 1;
                        if !id.is_valid() {
                            crate::messages::warn_unset_target(&mut self.state, &msg);
                        }
                        continue;
                    }
                    if !self.state.world.is_active(id) {
                        self.state.message_stats.dropped_inactive += 1;
                        continue;
                    }
                    let (delivery, flow) =
                        self.scripts.deliver_debuggable(&mut self.state, id, &msg);
                    match delivery {
                        Some(spark::Delivery::Delivered) => pump.deliveries += 1,
                        other => {
                            self.state.message_stats.dropped_unhandled += 1;
                            self.scripts
                                .warn_unhandled(&mut self.state, id, &msg, other);
                        }
                    }
                    if flow == Flow::Paused {
                        self.steps.push_front(Step::Messages(pump));
                        return Flow::Paused;
                    }
                }
                MessageTarget::Broadcast => {
                    let targets: Vec<EntityId> = self.state.instances.keys().copied().collect();
                    pump.broadcast = Some((msg, targets, 0));
                }
            }
        }
        self.state.message_stats.delivered += pump.deliveries as u64;
        if pump.deliveries > 0 {
            self.steps.push_front(Step::Lifecycle(Lifecycle::new()));
        }
        Flow::Done
    }
}
