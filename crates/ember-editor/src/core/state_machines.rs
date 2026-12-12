//! The live state machine view: every machine of `ember/state_machine.spk`
//! that a running script holds, with its current state, its time in that
//! state and the transitions it made recently.
//!
//! A state machine bug ("the guard never leaves Chase") is a question about
//! history, and the script's variables only show the present. Unreal's
//! State Tree debugger and Unity's Animator window answer it by showing the
//! active state and the last transitions while the game runs; this module
//! does the same for code-first machines. It samples the machines after
//! every game frame (`GameState::state_machines`) and notices each change
//! from the machine's own `changes` counter, so it needs nothing from the
//! script and costs the game nothing. Several changes inside one frame
//! show as one transition marked with how many it stands for.

use std::collections::{BTreeMap, VecDeque};

use ember_runtime::core::EntityId;
use ember_runtime::state::StateMachineView;
use serde::Serialize;

/// Transitions kept per machine.
pub const HISTORY: usize = 16;

/// Machines followed at most (a scene spawning machines without end stays
/// bounded).
pub const MAX_MACHINES: usize = 512;

/// One state change seen while the game ran.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Transition {
    /// The state left.
    pub from: String,
    /// The state entered.
    pub to: String,
    /// Game time of the frame it happened in (seconds since Play).
    pub at: f64,
    /// Seconds spent in `from` (as last seen before the change).
    pub after: f64,
    /// Changes the frame made (more than 1: only the first `from` and the
    /// last `to` are known).
    pub count: i64,
}

/// A machine and what it did lately.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct MachineEntry {
    /// The entity running the script.
    pub entity: EntityId,
    /// Position of the script in the entity's `Script` list.
    pub index: usize,
    /// The script's path.
    pub script: String,
    /// The variable holding the machine.
    pub variable: String,
    /// The current state.
    pub state: String,
    /// Seconds in the current state.
    pub elapsed: f64,
    /// State changes since the machine was made.
    pub changes: i64,
    /// Recent transitions, oldest first (at most [`HISTORY`]).
    pub recent: VecDeque<Transition>,
}

/// Key of a machine: entity, script position, variable.
type Key = (EntityId, usize, String);

/// The machines of a play session (see the module docs).
#[derive(Clone, Debug, Default)]
pub struct MachineMonitor {
    machines: BTreeMap<Key, MachineEntry>,
}

impl MachineMonitor {
    /// Takes in the machines as they are after a frame at game time `now`.
    /// Machines that are gone (their entity destroyed, their script
    /// removed) are dropped.
    pub fn sample(&mut self, views: Vec<StateMachineView>, now: f64) {
        let mut seen = BTreeMap::new();
        for v in views {
            let key: Key = (v.entity, v.index, v.variable.clone());
            let m = &v.machine;
            let entry = match self.machines.remove(&key) {
                Some(mut e) => {
                    let made = m.changes - e.changes;
                    if made > 0 {
                        let from = if made == 1 {
                            m.previous.clone()
                        } else {
                            e.state.clone()
                        };
                        e.recent.push_back(Transition {
                            from,
                            to: m.state.clone(),
                            at: now,
                            after: e.elapsed,
                            count: made,
                        });
                        while e.recent.len() > HISTORY {
                            e.recent.pop_front();
                        }
                    }
                    e.state.clone_from(&m.state);
                    e.elapsed = m.elapsed;
                    e.changes = m.changes;
                    e.script = v.script;
                    e
                }
                None => MachineEntry {
                    entity: v.entity,
                    index: v.index,
                    script: v.script,
                    variable: v.variable,
                    state: m.state.clone(),
                    elapsed: m.elapsed,
                    changes: m.changes,
                    recent: VecDeque::new(),
                },
            };
            if seen.len() < MAX_MACHINES {
                seen.insert(key, entry);
            }
        }
        self.machines = seen;
    }

    /// Every machine, by entity, script position and variable.
    pub fn machines(&self) -> impl Iterator<Item = &MachineEntry> {
        self.machines.values()
    }

    /// The machines of one entity.
    pub fn of_entity(&self, entity: EntityId) -> impl Iterator<Item = &MachineEntry> {
        self.machines.values().filter(move |m| m.entity == entity)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ember_runtime::library::MachineFields;

    fn view(state: &str, previous: &str, elapsed: f64, changes: i64) -> StateMachineView {
        StateMachineView {
            entity: EntityId(3),
            index: 0,
            script: "scripts/guard.spk".into(),
            variable: "brain".into(),
            machine: MachineFields {
                state: state.into(),
                previous: previous.into(),
                elapsed,
                frames: 0,
                changes,
            },
        }
    }

    #[test]
    fn changes_become_transitions_with_their_times() {
        let mut m = MachineMonitor::default();
        m.sample(vec![view("Idle", "Idle", 0.5, 0)], 0.5);
        m.sample(vec![view("Idle", "Idle", 1.0, 0)], 1.0);
        m.sample(vec![view("Chase", "Idle", 0.0, 1)], 1.1);
        let e = m.machines().next().unwrap();
        assert_eq!(e.state, "Chase");
        assert_eq!(
            e.recent.iter().collect::<Vec<_>>(),
            [&Transition {
                from: "Idle".into(),
                to: "Chase".into(),
                at: 1.1,
                after: 1.0,
                count: 1
            }]
        );
        // Two changes in one frame: one entry that says so.
        m.sample(vec![view("Idle", "Rest", 0.0, 3)], 1.2);
        let e = m.machines().next().unwrap();
        let last = e.recent.back().unwrap();
        assert_eq!(
            (last.from.as_str(), last.to.as_str(), last.count),
            ("Chase", "Idle", 2)
        );
        assert_eq!(m.of_entity(EntityId(3)).count(), 1);
        assert_eq!(m.of_entity(EntityId(4)).count(), 0);
        // The history is bounded; a machine that is gone is dropped.
        for i in 0..40 {
            m.sample(vec![view("A", "B", 0.0, 4 + i)], 2.0 + i as f64);
        }
        assert_eq!(m.machines().next().unwrap().recent.len(), HISTORY);
        m.sample(Vec::new(), 99.0);
        assert_eq!(m.machines().count(), 0);
    }
}
