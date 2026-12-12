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

use std::collections::BTreeMap;
use std::rc::Rc;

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
    /// Any entity that still has the instance (`on_destroy` of doomed
    /// entities).
    Any,
    /// Alive entities.
    Alive,
    /// Alive entities that are active in the hierarchy.
    AliveActive,
}

/// One queued hook call: the hook runs on every script of the entity in
/// list order (each script's call is its own step, so any of them can
/// pause in the debugger).
#[derive(Clone, Debug)]
pub(super) struct Call {
    pub(super) id: EntityId,
    pub(super) hook: Hook,
    pub(super) args: Vec<Value>,
    /// Position in the entity's script list of the next script to run.
    pub(super) slot: usize,
}

impl Call {
    /// `hook` on every script of `id`.
    pub(super) fn new(id: EntityId, hook: Hook, args: Vec<Value>) -> Self {
        Self {
            id,
            hook,
            args,
            slot: 0,
        }
    }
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
    /// Moves the path followers, patrols and nav agents and queues
    /// `on_destination_reached` and `on_path_end`.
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
    /// Plays the sequences and queues their events and endings.
    Sequences { dt: f64 },
    /// The end of `start()`: refreshes the cached global transforms (so
    /// whatever `on_start` moved is seen by rendering, picking and queries
    /// before the first frame) and syncs audio.
    StartEnd,
    /// Transforms, audio, UI drawing and scene switches at the end of a
    /// frame.
    FrameEnd { real_dt: f64 },
    /// Drops one script instance (`serial`) or all of an entity's after
    /// their `on_destroy` ran.
    RemoveInstance {
        id: EntityId,
        serial: Option<u64>,
        forget: bool,
    },
    /// Delivers the signals emitted by the call that just returned.
    Signals(Box<crate::signals::SignalPump>),
    /// The frame's coroutine pass (see `scripts::coroutines`): `None`
    /// until it began, then the script slots with coroutines and the one
    /// being resumed.
    Coroutines {
        hosts: Option<Vec<(EntityId, u64)>>,
        next: usize,
    },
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
            Self::Sequences { .. } => "sim: sequences",
            Self::StartEnd => "sim: start end",
            Self::FrameEnd { .. } => "sim: frame end",
            Self::Info(_) => "sim: log",
            Self::Signals(_) | Self::Coroutines { .. } => "scripts",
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
    /// `on_destroy` for instances whose script went away (removed from
    /// the list, disabled, swapped for another).
    Stale {
        stale: Vec<(EntityId, u64)>,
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
        ids: Option<Vec<(EntityId, u64)>>,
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
    /// A message being delivered.
    current: Option<Delivering>,
    /// A handler of the current message ran (so a pending step may have
    /// begun in one, see `ScriptRuntime::end_step_after_delivery`).
    ran: bool,
}

/// A message on its way to its receivers: each receiving entity's scripts
/// get it in list order.
#[derive(Debug)]
struct Delivering {
    msg: Message,
    /// The receivers (one for `send`, every scripted entity for
    /// `broadcast`).
    targets: Vec<EntityId>,
    /// The receiver being delivered to.
    next: usize,
    /// Its next script.
    slot: usize,
    /// Sent to one entity (undelivered messages are warned about).
    direct: bool,
    /// What the receiver's scripts made of it so far.
    outcome: Option<spark::Delivery>,
    /// Where it was sent, for the debugger (`None` while it is detached).
    origin: Option<Rc<crate::scripts::DebugOrigin>>,
}

/// The script instances of an entity that its list (`script`) still asks
/// for, matched in order by path: `(slot serial, list position)` for the
/// kept ones and the list positions with no instance. Slots left out are
/// stale.
fn match_slots(
    slots: &[crate::state::InstanceSlot],
    script: Option<&Script>,
) -> (Vec<(u64, usize)>, Vec<usize>) {
    let mut kept = Vec::new();
    let mut missing = Vec::new();
    let mut from = 0;
    for slot in script.into_iter().flat_map(Script::slots) {
        if slot.disabled || slot.path.is_empty() {
            continue;
        }
        match slots[from..].iter().position(|s| s.path == slot.path) {
            Some(k) => {
                kept.push((slots[from + k].serial, slot.index));
                from += k + 1;
            }
            None => missing.push(slot.index),
        }
    }
    (kept, missing)
}

impl Simulation {
    /// Queues steps in front of the queue, keeping their order.
    pub(super) fn push_front(&mut self, steps: impl IntoIterator<Item = Step>) {
        let steps: Vec<Step> = steps.into_iter().collect();
        for s in steps.into_iter().rev() {
            self.steps.push_front(s);
        }
    }

    /// Drains the step queue until it is empty or a hook pauses. Signals
    /// a step's script calls emitted are delivered right after it.
    pub(super) fn run_steps(&mut self) -> Flow {
        while let Some(step) = self.steps.pop_front() {
            let flow = self.exec(step);
            if !self.state.signals.is_empty() {
                let pump = crate::signals::SignalPump::take(&mut self.state);
                self.steps.push_front(Step::Signals(pump));
            }
            if flow == Flow::Paused {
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

    /// Dispatches a hook to every script of an entity through the
    /// debugger-aware path (the scripts after the first run as queued
    /// steps).
    fn hook(&mut self, id: EntityId, hook: Hook, args: &[Value]) -> Flow {
        self.next_call(vec![Call::new(id, hook, args.to_vec())], 0, Check::Any)
    }

    /// Dispatches a hook to one script instance of an entity.
    fn hook_slot(&mut self, id: EntityId, serial: u64, hook: Hook) -> Flow {
        self.scripts
            .call_debuggable(&mut self.state, id, serial, hook, &[])
    }

    #[allow(clippy::too_many_lines)]
    fn exec(&mut self, step: Step) -> Flow {
        let _scope = ember_core::profiler::scope(step.profile_name());
        match step {
            Step::StartBegin => {
                self.state.world.update_global_transforms();
                self.state.physics.sync_from_world(&self.state.world);
                crate::navigation::start(&mut self.state);
                crate::paths::start(&mut self.state);
                Flow::Done
            }
            Step::FrameBegin { real_dt } => {
                self.begin_frame_drawing();
                self.state.rumble_requests.clear();
                self.state.signal_calls = 0;
                self.scripts.begin_frame();
                self.state.time.advance(real_dt);
                self.state.input.set_fixed_context(false);
                // UI input first: clicks on UI are captured before gameplay (scripts and
                // input actions) sees them, and the `on_ui_*` hooks run before this
                // frame's updates.
                crate::ui::begin_frame(&mut self.state);
                let unscaled = self.state.time.unscaled_delta;
                self.update_actions(unscaled);
                // Online play: remote state is applied before anything runs, and the
                // network hooks and messages run after the UI's (so a Host button
                // clicked this frame sees its peers next frame, as everyone does).
                let net = crate::net::begin_frame(&mut self.state, real_dt);
                if !net.hooks.is_empty() || !net.functions.is_empty() {
                    let mut steps: Vec<Step> = net
                        .hooks
                        .into_iter()
                        .map(|(hook, args)| Step::CallAll { hook, args })
                        .collect();
                    steps.push(Step::Signals(crate::signals::SignalPump::with_calls(
                        net.functions,
                    )));
                    steps.push(Step::Lifecycle(Lifecycle::new()));
                    self.push_front(steps);
                }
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
                // Path followers and patrols move first, like scripts moving
                // things in `on_fixed_update`.
                let ended = crate::paths::fixed_update(&mut self.state, dt);
                let reached = crate::navigation::fixed_update(&mut self.state, dt);
                crate::paths::arrived(&mut self.state, &reached);
                let calls = reached
                    .into_iter()
                    .map(|id| Call::new(id, Hook::DestinationReached, Vec::new()))
                    .chain(
                        ended
                            .into_iter()
                            .map(|id| Call::new(id, Hook::PathEnd, Vec::new())),
                    )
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
                    // Coroutines resume after `on_update`, like Unity's.
                    Step::Coroutines {
                        hosts: None,
                        next: 0,
                    },
                    Step::Lifecycle(Lifecycle::new()),
                    // Messages are delivered after the lifecycle pass (new entities
                    // have run `on_start`, destroyed ones are gone); handlers may
                    // spawn or destroy entities, which a second pass takes care of.
                    Step::Messages(Box::default()),
                    Step::Animation { dt },
                    Step::Sequences { dt },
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
                    .map(|&id| Call::new(id, hook, args.clone()))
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
                let mut calls: Vec<Call> = crate::animation::update(&mut self.state, dt)
                    .into_iter()
                    .map(|(id, name)| Call::new(id, Hook::AnimationEvent, vec![Value::str(&name)]))
                    .collect();
                // Montages that ended (after their last notifies).
                calls.extend(
                    crate::montage::take_ended(&mut self.state)
                        .into_iter()
                        .map(|m| {
                            Call::new(
                                m.entity,
                                Hook::MontageEnded,
                                vec![
                                    Value::str(&m.clip),
                                    Value::str(&m.slot),
                                    Value::Bool(m.interrupted),
                                ],
                            )
                        }),
                );
                // IK adjusts the poses the animators just wrote; `on_late_update` still
                // has the last word.
                let state = &mut self.state;
                crate::ik::update(
                    &state.world,
                    Some(&state.physics),
                    &mut state.ik,
                    &mut state.log,
                    dt as f32,
                );
                self.push_front([Step::Calls {
                    calls,
                    next: 0,
                    check: Check::AliveActive,
                }]);
                Flow::Done
            }
            Step::Sequences { dt } => {
                // After the animators (animation sections override their pose), before
                // `on_late_update`; events run first, then the functions event keys call,
                // then `on_sequence_finished`.
                let calls = crate::sequencer::update(&mut self.state, dt);
                let event = |(id, name): (EntityId, String)| {
                    Call::new(id, Hook::SequenceEvent, vec![Value::str(&name)])
                };
                let events: Vec<Call> = calls.events.into_iter().map(event).collect();
                let finished: Vec<Call> = calls
                    .finished
                    .into_iter()
                    .map(|(id, path)| {
                        Call::new(id, Hook::SequenceFinished, vec![Value::str(&path)])
                    })
                    .collect();
                self.push_front([
                    Step::Calls {
                        calls: events,
                        next: 0,
                        check: Check::AliveActive,
                    },
                    Step::Signals(crate::signals::SignalPump::with_calls(calls.functions)),
                    Step::Calls {
                        calls: finished,
                        next: 0,
                        check: Check::AliveActive,
                    },
                ]);
                Flow::Done
            }
            Step::StartEnd => {
                self.state.world.update_global_transforms();
                self.keep_play_from_spot();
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
            Step::RemoveInstance { id, serial, forget } => {
                match serial {
                    Some(serial) => {
                        if let Some(slots) = self.state.instances.get_mut(&id) {
                            slots.retain(|s| s.serial != serial);
                            if slots.is_empty() {
                                self.state.instances.remove(&id);
                            }
                        }
                    }
                    None => {
                        self.state.instances.remove(&id);
                    }
                }
                if forget {
                    self.scripts.forget(id);
                }
                Flow::Done
            }
            Step::Signals(pump) => self.signals(pump),
            Step::Coroutines { hosts, next } => self.coroutines(hosts, next),
        }
    }

    /// Runs `calls[next]` on its entity's next script (if the entity
    /// still qualifies) after queueing the rest: the entity's later
    /// scripts, then the later calls.
    fn next_call(&mut self, mut calls: Vec<Call>, next: usize, check: Check) -> Flow {
        let Some(call) = calls.get_mut(next) else {
            return Flow::Done;
        };
        let id = call.id;
        let hook = call.hook;
        let (serial, more_slots) = match self.state.instances.get(&id) {
            Some(slots) => (
                slots.get(call.slot).map(|s| s.serial),
                call.slot + 1 < slots.len(),
            ),
            None => (None, false),
        };
        let args = if more_slots {
            call.args.clone()
        } else {
            std::mem::take(&mut call.args)
        };
        if more_slots {
            call.slot += 1;
            self.steps.push_front(Step::Calls { calls, next, check });
        } else if next + 1 < calls.len() {
            self.steps.push_front(Step::Calls {
                calls,
                next: next + 1,
                check,
            });
        }
        let Some(serial) = serial else {
            return Flow::Done;
        };
        let runs = match check {
            Check::Any => true,
            Check::Alive => self.state.is_alive(id),
            // Activity is checked right before each call, so an entity
            // deactivated by an earlier script this frame is skipped too.
            Check::AliveActive => self.state.is_alive(id) && self.state.world.is_active(id),
        };
        if runs {
            self.scripts
                .call_debuggable(&mut self.state, id, serial, hook, &args)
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
                return self.next_call(vec![Call::new(t, hook, args)], 0, Check::Alive);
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
                    // Scripts added, removed, disabled, swapped or reordered.
                    let scripted: Vec<(EntityId, Script)> = {
                        let mut v: Vec<(EntityId, Script)> = self
                            .state
                            .world
                            .ecs()
                            .query::<(&Uid, &Script)>()
                            .iter()
                            .filter(|(_, s)| s.slots().any(|x| !x.disabled && !x.path.is_empty()))
                            .map(|(u, s)| (u.0, s.clone()))
                            .collect();
                        v.sort_by_key(|(id, _)| *id);
                        v
                    };
                    let wanted: BTreeMap<EntityId, &Script> =
                        scripted.iter().map(|(id, s)| (*id, s)).collect();
                    let mut stale: Vec<(EntityId, u64)> = Vec::new();
                    for (id, slots) in &self.state.instances {
                        let (kept, _) = match_slots(slots, wanted.get(id).copied());
                        stale.extend(
                            slots
                                .iter()
                                .filter(|s| !kept.iter().any(|(k, _)| *k == s.serial))
                                .map(|s| (*id, s.serial)),
                        );
                    }
                    lc.phase = LcPhase::Stale {
                        stale,
                        next: 0,
                        scripted,
                    };
                }
                LcPhase::Stale {
                    stale,
                    next,
                    scripted,
                } => {
                    let Some(&(id, serial)) = stale.get(next) else {
                        lc.phase = LcPhase::Scripted { scripted, next: 0 };
                        continue;
                    };
                    let last = self
                        .state
                        .instances
                        .get(&id)
                        .is_none_or(|slots| slots.iter().all(|s| s.serial == serial));
                    let forget = last && !scripted.iter().any(|(e, _)| *e == id);
                    lc.phase = LcPhase::Stale {
                        stale,
                        next: next + 1,
                        scripted,
                    };
                    self.push_front([
                        Step::RemoveInstance {
                            id,
                            serial: Some(serial),
                            forget,
                        },
                        Step::Lifecycle(lc),
                    ]);
                    return self.hook_slot(id, serial, Hook::Destroy);
                }
                LcPhase::Scripted { scripted, next } => {
                    let Some((id, script)) = scripted.get(next).cloned() else {
                        lc.phase = LcPhase::Start { ids: None, next: 0 };
                        continue;
                    };
                    let slots = self.state.instances.get(&id);
                    let (kept, missing) =
                        match_slots(slots.map_or(&[][..], |v| v.as_slice()), Some(&script));
                    // A script that went away while earlier hooks of this
                    // pass ran: destroy it, then look at this entity again.
                    let gone = slots.and_then(|slots| {
                        slots
                            .iter()
                            .find(|s| !kept.iter().any(|(k, _)| *k == s.serial))
                            .map(|s| s.serial)
                    });
                    if let Some(serial) = gone {
                        lc.phase = LcPhase::Scripted { scripted, next };
                        self.push_front([
                            Step::RemoveInstance {
                                id,
                                serial: Some(serial),
                                forget: false,
                            },
                            Step::Lifecycle(lc),
                        ]);
                        return self.hook_slot(id, serial, Hook::Destroy);
                    }
                    let creates = !missing.is_empty()
                        && !self.state.pending_destroy.contains(&id)
                        && self.state.world.is_active(id);
                    let fresh: Vec<crate::state::InstanceSlot> = if creates {
                        let mut v = Vec::with_capacity(missing.len());
                        for &index in &missing {
                            if let Some(slot) = script.slot(index) {
                                v.push(self.scripts.create_slot(
                                    &mut self.state,
                                    id,
                                    index,
                                    slot.path,
                                    slot.fields,
                                ));
                            }
                        }
                        v
                    } else {
                        Vec::new()
                    };
                    let reorder = kept
                        .iter()
                        .zip(self.state.instances.get(&id).into_iter().flatten())
                        .any(|((serial, index), slot)| {
                            slot.serial != *serial || slot.source != *index
                        });
                    if !fresh.is_empty() || reorder {
                        let mut old = self.state.instances.remove(&id).unwrap_or_default();
                        let mut all: Vec<crate::state::InstanceSlot> = Vec::new();
                        for (serial, index) in &kept {
                            if let Some(k) = old.iter().position(|s| s.serial == *serial) {
                                let mut slot = old.swap_remove(k);
                                slot.source = *index;
                                all.push(slot);
                            }
                        }
                        all.extend(fresh);
                        all.sort_by_key(|s| s.source);
                        self.state.instances.insert(id, all);
                        lc.changed = true;
                        if creates {
                            self.scripts.check_connections(&mut self.state, id, &script);
                        }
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
                            .filter(|(id, _)| self.state.world.is_active(**id))
                            .flat_map(|(id, slots)| {
                                slots
                                    .iter()
                                    .filter(|s| !s.started)
                                    .map(move |s| (*id, s.serial))
                            })
                            .collect()
                    });
                    let Some(&(id, serial)) = ids.get(next) else {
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
                    match self.state.slot_mut(id, serial) {
                        Some(slot) if !slot.started => slot.started = true,
                        _ => continue,
                    }
                    lc.changed = true;
                    self.steps.push_front(Step::Lifecycle(lc));
                    return self.hook_slot(id, serial, Hook::Start);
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
                            crate::signals::forget_entity(&mut self.state, id);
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

    /// Ends a line step that outlived the signal or message receiver it was
    /// made in (see `ScriptRuntime::end_step_after_delivery`) and says so
    /// in the console: `what` ran, its `sender` already returned.
    fn end_step_after_delivery(&mut self, what: &str, sender: &str) {
        if self.scripts.end_step_after_delivery() {
            self.state.log.info(
                "debugger",
                format!(
                    "stepped out of {what}: its {sender} already returned, so the game continues"
                ),
            );
        }
    }

    /// Where `msg` was sent, for the debugger.
    fn message_origin(&self, msg: &Message) -> crate::scripts::DebugOrigin {
        let source = EntityId(msg.sender);
        let mut frames = crate::signals::origin_frames(&msg.trace);
        if frames.is_empty()
            && let Some(site) = &msg.site
        {
            frames.push(crate::scripts::DebugFrame {
                function: String::new(),
                path: site.path.to_string(),
                line: site.line,
                col: site.col,
            });
        }
        let script = frames
            .first()
            .map(|f| f.path.clone())
            .or_else(|| self.state.script_path(source).map(str::to_string))
            .unwrap_or_default();
        crate::scripts::DebugOrigin {
            kind: crate::scripts::OriginKind::Message,
            name: crate::messages::type_name(&msg.value),
            source: msg.sender,
            source_name: self.state.world.name(source),
            script,
            frames,
        }
    }

    /// Delivers the next queued message (see [`crate::messages`]): budgets,
    /// dead receivers, broadcasts, every script of a receiver in list
    /// order. A lifecycle pass follows if any handler ran.
    fn messages(&mut self, mut pump: Box<MessagePump>) -> Flow {
        if pump.processed == 0 && pump.current.is_none() {
            if self.state.messages.is_empty() {
                return Flow::Done;
            }
            self.state.message_queue_overflowed = false;
        }
        loop {
            if let Some(mut d) = pump.current.take() {
                let Some(&id) = d.targets.get(d.next) else {
                    continue;
                };
                if d.slot == 0 && !d.direct {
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
                        d.next += 1;
                        pump.current = Some(d);
                        continue;
                    }
                }
                let serial = self
                    .state
                    .instances
                    .get(&id)
                    .and_then(|slots| slots.get(d.slot))
                    .map(|s| s.serial);
                let Some(serial) = serial else {
                    // Every script of this receiver had its turn.
                    if d.outcome == Some(spark::Delivery::Delivered) {
                        pump.deliveries += 1;
                    } else if d.direct {
                        self.state.message_stats.dropped_unhandled += 1;
                        self.scripts
                            .warn_unhandled(&mut self.state, id, &d.msg, d.outcome);
                    }
                    d.next += 1;
                    d.slot = 0;
                    d.outcome = None;
                    pump.current = Some(d);
                    continue;
                };
                pump.ran = true;
                self.scripts.call_origin = d.origin.clone();
                let (delivery, flow) =
                    self.scripts
                        .deliver_debuggable(&mut self.state, id, serial, &d.msg);
                if flow == Flow::Done {
                    self.scripts.call_origin = None;
                }
                d.outcome = crate::scripts::merge_delivery(d.outcome, delivery);
                d.slot += 1;
                pump.current = Some(d);
                if flow == Flow::Paused {
                    self.steps.push_front(Step::Messages(pump));
                    return Flow::Paused;
                }
                continue;
            }
            // The next message (or the rest of the frame) is not where a
            // step made in a handler of the last one should stop.
            if std::mem::take(&mut pump.ran) {
                self.end_step_after_delivery("an `on_message` handler", "sender");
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
            let origin = self
                .scripts
                .is_debugging()
                .then(|| Rc::new(self.message_origin(&msg)));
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
                    pump.current = Some(Delivering {
                        msg,
                        targets: vec![id],
                        next: 0,
                        slot: 0,
                        direct: true,
                        outcome: None,
                        origin,
                    });
                }
                MessageTarget::Broadcast => {
                    let targets: Vec<EntityId> = self.state.instances.keys().copied().collect();
                    pump.current = Some(Delivering {
                        msg,
                        targets,
                        next: 0,
                        slot: 0,
                        direct: false,
                        outcome: None,
                        origin,
                    });
                }
            }
        }
        self.state.message_stats.delivered += pump.deliveries as u64;
        if pump.deliveries > 0 {
            self.steps.push_front(Step::Lifecycle(Lifecycle::new()));
        }
        Flow::Done
    }

    /// Runs the coroutine pass from host `next` on: one coroutine per
    /// step, so a pause in the debugger stops right after it and the
    /// signals it emitted are delivered before the next one runs.
    fn coroutines(&mut self, hosts: Option<Vec<(EntityId, u64)>>, mut next: usize) -> Flow {
        let hosts = match hosts {
            Some(h) => h,
            None => self.scripts.begin_coroutine_pass(&mut self.state),
        };
        while let Some(&(id, serial)) = hosts.get(next) {
            match self.scripts.resume_coroutine(&mut self.state, id, serial) {
                None => next += 1,
                Some(flow) => {
                    self.steps.push_front(Step::Coroutines {
                        hosts: Some(hosts),
                        next,
                    });
                    return flow;
                }
            }
        }
        Flow::Done
    }

    /// Delivers the signals of `pump` (see [`crate::signals`]): each
    /// connected function is its own debuggable call.
    fn signals(&mut self, mut pump: Box<crate::signals::SignalPump>) -> Flow {
        let before = pump.origin();
        let next = pump.next(&mut self.state);
        let origin = pump.origin();
        // A step made in a connected function that ran to its end: the
        // next connected function of the same emission is where it stops;
        // anything else (the game's next hook) is not "the caller".
        let same_emission =
            next.is_some() && matches!((&before, &origin), (Some(a), Some(b)) if Rc::ptr_eq(a, b));
        if pump.ran && !same_emission {
            let what = before.as_ref().map_or_else(
                || "the event function".to_string(),
                |o| format!("signal `{}`", o.name),
            );
            self.end_step_after_delivery(&what, "emitter");
        }
        let Some((id, serial, function, args)) = next else {
            return Flow::Done;
        };
        pump.ran = true;
        self.steps.push_front(Step::Signals(pump));
        // An entity `world.destroy` scheduled this frame still exists until
        // the frame's destroy pass, so its connected functions run: a
        // `died` handler on the dying entity itself (or on another one
        // destroyed this frame) sees the signal emitted before the destroy,
        // like Godot's `queue_free` and Unity's `Destroy`.
        if !self.state.world.contains(id) || !self.state.world.is_active(id) {
            return Flow::Done;
        }
        // The debugger shows where the signal came from while the
        // connected function is paused.
        self.scripts.call_origin = origin;
        let flow =
            self.scripts
                .call_function_debuggable(&mut self.state, id, serial, &function, &args);
        if flow == Flow::Done {
            self.scripts.call_origin = None;
        }
        flow
    }
}
