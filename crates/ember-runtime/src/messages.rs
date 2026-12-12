//! Typed messages between scripted entities.
//!
//! Scripts send values with `target.send(value)` and `broadcast(value)`;
//! a script receives them by defining `fn on_message(msg: T)` (optionally
//! `fn on_message(msg: T, from: entity)`), one handler per message type
//! `T`, usually enums declared in a module that sender and receiver both
//! import. The compiler checks both ends against `T`; the engine checks the
//! value's type once more at delivery, so a message only ever reaches a
//! handler that accepts exactly its type. Every script of the receiving
//! entity with such a handler gets it, in list order.
//!
//! Why a queue instead of direct calls: a script cannot re-enter the VM
//! while it is running, and delivering at one well-defined point keeps the
//! frame deterministic. Messages are delivered **once per frame, after
//! `on_update` and the lifecycle pass** (entities spawned this frame have
//! run `on_start`; entities destroyed this frame are gone), in the order
//! they were sent. Messages sent by handlers are delivered in the same
//! phase, up to a per-frame budget; the rest are dropped with a warning so a
//! feedback loop of messages can never hang a frame. Messages to destroyed
//! entities are dropped silently and counted.
//!
//! Entities that are not active in the hierarchy (a pooled bullet, a hidden
//! menu panel) receive no messages either, consistent with every other hook:
//! a direct message to one is dropped and counted in
//! [`MessageStats::dropped_inactive`], and broadcasts skip them. Messages are
//! not queued for later — an entity reactivated a minute later must not
//! react to a minute-old "hit" — so a script that needs to reach a pooled
//! entity reactivates it first (the hierarchy change is applied before
//! delivery).
//!
//! A message to an entity that is *not set* (an `export var target: entity`
//! nobody assigned in the inspector, a variable never assigned) reaches no
//! one and is always a mistake, so it is reported once per `send` call and
//! sending entity, as a warning at the call ([`spark::Message::site`]).
//! (A target destroyed since is normal gameplay — the enemy died this
//! frame — and stays silent.) With the debugger's "Pause on errors"
//! a `send` to an unset entity pauses right after the call.

use serde::Serialize;
use spark::{Delivery, HostRegistry, Message, MessageTarget};

use crate::scripts::ScriptRuntime;
use crate::state::GameState;
use ember_core::EntityId;

/// Name of the message handler hook.
pub const MESSAGE_HOOK: &str = "on_message";

/// Maximum number of messages processed in one frame (including messages
/// sent by message handlers during delivery).
pub const MAX_MESSAGES_PER_FRAME: usize = 4096;

/// Maximum number of messages waiting for delivery; further messages are
/// dropped (and counted in [`MessageStats::dropped_budget`]).
pub const MAX_QUEUED_MESSAGES: usize = 65_536;

/// Maximum number of `on_message` calls in one frame (a broadcast reaches
/// every script whose handler accepts it).
pub const MAX_DELIVERIES_PER_FRAME: usize = 16_384;

/// Cumulative message counters of a running game.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize)]
pub struct MessageStats {
    /// Messages queued by scripts.
    pub sent: u64,
    /// `on_message` calls made.
    pub delivered: u64,
    /// Messages whose target entity no longer existed.
    pub dropped_dead: u64,
    /// Messages whose target entity was inactive in the hierarchy.
    pub dropped_inactive: u64,
    /// Messages to an entity whose script has no handler for their type.
    pub dropped_unhandled: u64,
    /// Messages dropped because a frame's message budget was used up.
    pub dropped_budget: u64,
}

/// Enables messages in the engine's script registry.
pub(crate) fn register(r: &mut HostRegistry<GameState>) -> Result<(), String> {
    r.enable_messages(MESSAGE_HOOK)
        .map_err(|e| format!("{MESSAGE_HOOK}: {e}"))
}

/// Most distinct `send` calls warned about in one game (each is listed
/// once; beyond this they are only counted).
const MAX_SEND_WARNINGS: usize = 256;

/// Warns (once per `send` call and sending entity) about a message whose
/// target entity is not set.
pub(crate) fn warn_unset_target(state: &mut GameState, msg: &Message) {
    let Some(site) = &msg.site else {
        return;
    };
    if state.send_warned.len() >= MAX_SEND_WARNINGS {
        return;
    }
    let key = (site.path.to_string(), site.line, site.col, msg.sender);
    if !state.send_warned.insert(key) {
        return;
    }
    let why = spark::UNSET_TARGET_WARNING;
    let sender = EntityId(msg.sender);
    let name = state.world.name(sender);
    state.log.warn(
        site.path.to_string(),
        format!(
            "entity {sender} ({name}): {}:{}:{}: {why}",
            site.path, site.line, site.col
        ),
    );
}

/// A message value's type as users read it: script types with their
/// module (`combat.Hit`, two modules may declare types of the same name),
/// others by kind.
pub(crate) fn type_name(value: &spark::Value) -> String {
    let qualified = |module: &str, name: &str| {
        let file = module.rsplit('/').next().unwrap_or(module);
        let stem = file.split('.').next().unwrap_or(file);
        format!("{stem}.{name}")
    };
    match value {
        spark::Value::Struct(s) => qualified(s.ty().module(), s.ty().name()),
        spark::Value::Enum(e) => qualified(e.ty().module(), e.ty().name()),
        _ => value.kind_name().to_string(),
    }
}

/// Moves messages a script call queued on a VM into the game's message
/// queue (bounded by [`MAX_QUEUED_MESSAGES`]).
pub(crate) fn queue_messages(state: &mut GameState, msgs: Vec<Message>) {
    if msgs.is_empty() {
        return;
    }

    state.message_stats.sent += msgs.len() as u64;
    let room = MAX_QUEUED_MESSAGES.saturating_sub(state.messages.len());
    let dropped = msgs.len().saturating_sub(room);
    state.messages.extend(msgs.into_iter().take(room));
    if dropped > 0 {
        state.message_stats.dropped_budget += dropped as u64;
        // Warn once per delivery phase.
        if !std::mem::replace(&mut state.message_queue_overflowed, true) {
            state.log.warn(
                    "engine",
                    format!(
                        "message queue full: messages beyond {MAX_QUEUED_MESSAGES} waiting for delivery are dropped"
                    ),
                );
        }
    }
}

impl ScriptRuntime {
    /// Moves the messages queued on the VM by the last script call into the
    /// game's message queue.
    pub(crate) fn collect_messages(&mut self, state: &mut GameState) {
        let msgs = self.vm_mut().take_messages();
        queue_messages(state, msgs);
    }

    /// Delivers the queued messages (see the module docs). Returns the
    /// number of `on_message` calls made.
    pub fn deliver_messages(&mut self, state: &mut GameState) -> usize {
        state.message_queue_overflowed = false;
        let mut processed = 0usize;
        let mut deliveries = 0usize;
        while let Some(msg) = state.messages.pop_front() {
            if processed >= MAX_MESSAGES_PER_FRAME || deliveries >= MAX_DELIVERIES_PER_FRAME {
                let dropped = 1 + state.messages.len();
                state.messages.clear();
                state.message_stats.dropped_budget += dropped as u64;
                state.log.warn(
                    "engine",
                    format!(
                        "message budget exceeded: {dropped} message(s) dropped this frame (at most {MAX_MESSAGES_PER_FRAME} messages and {MAX_DELIVERIES_PER_FRAME} deliveries per frame)"
                    ),
                );
                break;
            }
            processed += 1;
            match msg.target {
                MessageTarget::Entity(raw) => {
                    let id = EntityId(raw);
                    if !state.is_alive(id) {
                        state.message_stats.dropped_dead += 1;
                        if !id.is_valid() {
                            warn_unset_target(state, &msg);
                        }
                        continue;
                    }
                    if !state.world.is_active(id) {
                        state.message_stats.dropped_inactive += 1;
                        continue;
                    }
                    match self.deliver_to(state, id, &msg) {
                        Some(Delivery::Delivered) => deliveries += 1,
                        other => {
                            state.message_stats.dropped_unhandled += 1;
                            self.warn_unhandled(state, id, &msg, other);
                        }
                    }
                }
                MessageTarget::Broadcast => {
                    let targets: Vec<EntityId> = state.instances.keys().copied().collect();
                    for id in targets {
                        if deliveries >= MAX_DELIVERIES_PER_FRAME {
                            // Cut off: the remaining receivers miss it.
                            state.message_stats.dropped_budget += 1;
                            state.log.warn(
                                "engine",
                                format!(
                                    "message budget exceeded: a broadcast reached only some receivers (at most {MAX_DELIVERIES_PER_FRAME} deliveries per frame)"
                                ),
                            );
                            break;
                        }
                        if state.is_alive(id)
                            && state.world.is_active(id)
                            && self.deliver_to(state, id, &msg) == Some(Delivery::Delivered)
                        {
                            deliveries += 1;
                        }
                    }
                }
            }
        }
        state.message_stats.delivered += deliveries as u64;
        deliveries
    }

    /// Logs (once per receiving script and message type) a message that
    /// reached an entity without a matching handler.
    pub(crate) fn warn_unhandled(
        &mut self,
        state: &mut GameState,
        id: EntityId,
        msg: &Message,
        outcome: Option<Delivery>,
    ) {
        let path = state.script_path(id).unwrap_or("").to_string();
        let type_name = type_name(&msg.value);
        if !state
            .message_warned
            .insert((path.clone(), type_name.clone()))
        {
            return;
        }
        let reason = match outcome {
            Some(Delivery::TypeMismatch) => {
                let accepted: Vec<String> = state
                    .instances
                    .get(&id)
                    .into_iter()
                    .flatten()
                    .filter_map(|s| s.instance.as_ref())
                    .flat_map(|i| i.module().message_types().map(|t| format!("`{t}`")))
                    .fold(Vec::new(), |mut v, t| {
                        if !v.contains(&t) {
                            v.push(t);
                        }
                        v
                    });
                if accepted.len() == 1 {
                    format!("its `{MESSAGE_HOOK}` accepts {}", accepted[0])
                } else {
                    format!(
                        "its `{MESSAGE_HOOK}` handlers accept {}",
                        accepted.join(", ")
                    )
                }
            }
            Some(Delivery::NoHandler) => format!("its script defines no `{MESSAGE_HOOK}`"),
            _ => "it runs no script".to_string(),
        };
        state.log.warn(
            if path.is_empty() {
                "engine"
            } else {
                path.as_str()
            },
            format!("entity {id}: a message of type `{type_name}` was dropped because {reason}"),
        );
    }
}
