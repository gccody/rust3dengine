//! Coroutines: functions that run over several frames.
//!
//! A coroutine is a call that can stop in the middle (`wait(1.5)`,
//! `wait_frames(2)`, `wait_until(cond)`, `wait_signal(sig)`) and continue
//! later where it left off, with its locals intact. Scripts start them
//! with `start(f, args...)`, which returns a `coroutine` handle
//! (`h.running()`, `h.stop()`); a hook or other host-called function
//! that waits runs as one too (see [`Instance`](crate::Instance)).
//!
//! **Where they live.** Each [`Instance`](crate::Instance) owns a
//! [`CoTable`]: its coroutines in start order, each either not started
//! yet (its arguments), or suspended (its saved interpreter frames and
//! registers, and what it waits for). Dropping the instance — the entity
//! is destroyed, the script removed — drops its coroutines: cancellation
//! needs no bookkeeping. During a call the instance lends its table to
//! the VM (only for modules that use coroutines), so `start`, `stop` and
//! `running()` work on it directly.
//!
//! **How they suspend.** A function that waits is *suspending*, which the
//! checker infers (`check/coroutine.rs`). Suspending functions always run
//! in the interpreter: its frames are explicit data, so a wait returns
//! from the interpreter loop with the frames still on the VM's stacks,
//! and they are moved into the coroutine. Resuming moves them back and
//! continues the loop at the instruction after the wait. Everything a
//! coroutine calls that does not wait is ordinary code and runs at full
//! speed on any tier (interpreter, JIT, ahead-of-time code); since such
//! code cannot reach a wait, no native frame is ever on the stack when a
//! coroutine suspends.
//!
//! **When they run.** The host runs *coroutine passes* (the engine: once
//! a frame, after `on_update`). [`Instance::advance_coroutines`] counts
//! down timers and frames; then [`Instance::resume_next_coroutine`]
//! resumes every coroutine that is due, in start order. A coroutine
//! started during the pass runs in the same pass, after those started
//! before it; each runs at most once per pass. Hosts visit instances in a
//! fixed order (the engine: ascending entity id), so resumption is
//! deterministic.
//!
//! [`Instance::advance_coroutines`]: crate::Instance::advance_coroutines
//! [`Instance::resume_next_coroutine`]: crate::Instance::resume_next_coroutine

use crate::value::Value;
use crate::vm::{Frame, Pos};
use std::fmt;
use std::rc::Rc;

/// Most coroutines one instance may have at once; `start` beyond it is a
/// runtime error (a `start` in `on_update` would otherwise grow without
/// bound).
pub const MAX_COROUTINES: usize = 4096;

/// Time waits end when less than this is left: frame times summed up do
/// not add up exactly (ten frames of 0.1 s leave 1e-16 s of a 1 s wait).
const TIME_EPSILON: f64 = 1e-6;

/// What a coroutine waits for.
#[derive(Clone, Debug, PartialEq)]
pub enum Wait {
    /// Started, not run yet: it runs in the next coroutine pass.
    Start,
    /// `wait(seconds)`: game time still to wait.
    Seconds(f64),
    /// `wait_realtime(seconds)`: unscaled time still to wait.
    Realtime(f64),
    /// `wait_frames(n)` (and `wait_until`, a frame at a time): passes still
    /// to wait.
    Frames(u64),
    /// `wait_signal(sig)`: the signal `signal` of script `script` on
    /// `entity`.
    Signal {
        /// The emitting entity.
        entity: u64,
        /// The script declaring the signal.
        script: Rc<str>,
        /// The signal's name.
        signal: Rc<str>,
    },
}

impl fmt::Display for Wait {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Wait::Start => f.write_str("starting"),
            Wait::Seconds(s) => write!(f, "wait {s:.2} s"),
            Wait::Realtime(s) => write!(f, "wait_realtime {s:.2} s"),
            Wait::Frames(1) => f.write_str("next frame"),
            Wait::Frames(n) => write!(f, "wait {n} frames"),
            Wait::Signal { entity, signal, .. } => {
                write!(f, "signal `{signal}` of entity {entity}")
            }
        }
    }
}

/// A suspended coroutine's interpreter state.
pub(crate) struct Saved {
    /// Registers `0..top` of the coroutine's frames.
    pub(crate) regs: Vec<Value>,
    /// Frames below the innermost one (outermost first).
    pub(crate) frames: Vec<Frame>,
    /// Where the innermost frame continues.
    pub(crate) pos: Pos,
}

impl fmt::Debug for Saved {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Saved")
            .field("regs", &self.regs.len())
            .field("frames", &self.frames.len())
            .finish_non_exhaustive()
    }
}

/// Where a coroutine is.
#[derive(Debug)]
pub(crate) enum CoState {
    /// Not run yet: its arguments.
    New(Vec<Value>),
    /// Suspended at a wait.
    Suspended(Box<Saved>),
    /// Running now (its state is on the VM's stacks), or paused in the
    /// debugger.
    Running,
}

/// One coroutine.
#[derive(Debug)]
pub(crate) struct Co {
    /// Handle id (`Value::Int`), unique per instance and never 0.
    pub(crate) id: i64,
    /// The function it runs.
    pub(crate) func: u32,
    pub(crate) state: CoState,
    pub(crate) wait: Wait,
    /// Due in the current pass.
    pub(crate) ready: bool,
    /// The last pass it ran in (it runs at most once per pass).
    pub(crate) ran_in: u64,
    /// Stopped while it was running: it ends at its next wait.
    pub(crate) stopped: bool,
    /// The frame ([`Vm::begin_frame`](crate::Vm::begin_frame)) it began
    /// its current wait in, until the next pass: a wait that began before
    /// its frame's pass (in `on_update`) does not count that frame's
    /// time, which had passed before the wait began.
    pub(crate) waited_in: Option<u64>,
}

/// An instance's coroutines (see the module docs).
#[derive(Debug, Default)]
pub(crate) struct CoTable {
    /// Low 32 bits of the owning instance's id: the high half of every
    /// handle, so a handle from another script is recognised.
    owner: u32,
    /// Sequence number of the last coroutine started.
    seq: u32,
    /// The coroutines, in start order.
    pub(crate) list: Vec<Co>,
    /// The current pass (see [`CoTable::advance`]).
    pass: u64,
    /// Coroutines waiting for a signal.
    signal_waiters: usize,
}

/// Message of a handle from another script.
const FOREIGN_HANDLE: &str = "this coroutine was started by another script: only the script that started a coroutine can stop or query it (send that script a message instead)";

impl CoTable {
    /// An empty table for the instance with id `instance`.
    pub(crate) fn new(instance: u64) -> Self {
        Self {
            owner: instance as u32,
            ..Self::default()
        }
    }

    /// Number of coroutines (running, suspended or not started).
    pub(crate) fn len(&self) -> usize {
        self.list.len()
    }

    /// Queues a coroutine of `func` with `args`; its handle.
    pub(crate) fn start(&mut self, func: u32, args: Vec<Value>) -> Result<i64, String> {
        if self.list.len() >= MAX_COROUTINES {
            return Err(format!(
                "too many coroutines (at most {MAX_COROUTINES} per script instance); is `start` called every frame?"
            ));
        }
        self.seq = self.seq.wrapping_add(1).max(1);
        let id = ((u64::from(self.owner) << 32) | u64::from(self.seq)) as i64;
        self.list.push(Co {
            id,
            func,
            state: CoState::New(args),
            wait: Wait::Start,
            ready: true,
            ran_in: 0,
            stopped: false,
            waited_in: None,
        });
        Ok(id)
    }

    /// Checks that `id` is 0 or one of this table's handles.
    fn own(&self, id: i64) -> Result<(), String> {
        if id != 0 && (id as u64 >> 32) as u32 != self.owner {
            return Err(FOREIGN_HANDLE.to_string());
        }
        Ok(())
    }

    /// `h.running()`: started and not finished or stopped.
    pub(crate) fn running(&self, id: i64) -> Result<bool, String> {
        self.own(id)?;
        Ok(id != 0 && self.list.iter().any(|c| c.id == id && !c.stopped))
    }

    /// `h.stop()`. A coroutine that is running now (it stops itself, or a
    /// function it called does) ends at its next wait.
    pub(crate) fn stop(&mut self, id: i64) -> Result<(), String> {
        self.own(id)?;
        if let Some(i) = self.list.iter().position(|c| c.id == id) {
            if matches!(self.list[i].state, CoState::Running) {
                self.list[i].stopped = true;
            } else {
                let co = self.list.remove(i);
                if matches!(co.wait, Wait::Signal { .. }) {
                    self.signal_waiters = self.signal_waiters.saturating_sub(1);
                }
            }
        }
        Ok(())
    }

    /// `stop_coroutines()`: stops every coroutine; returns how many.
    pub(crate) fn stop_all(&mut self) -> usize {
        let before = self.list.len();
        self.list.retain_mut(|c| {
            if matches!(c.state, CoState::Running) {
                c.stopped = true;
                true
            } else {
                false
            }
        });
        self.signal_waiters = 0;
        before - self.list.len()
    }

    /// Begins the pass of frame `frame`: counts `dt` seconds of game time,
    /// `unscaled` seconds of real time and one frame down, and marks the
    /// coroutines that are due.
    pub(crate) fn advance(&mut self, frame: u64, dt: f64, unscaled: f64) {
        self.pass += 1;
        for c in &mut self.list {
            if c.waited_in.take() == Some(frame) && !matches!(c.wait, Wait::Start) {
                // It began waiting earlier in this frame: count from the next.
                continue;
            }
            match &mut c.wait {
                Wait::Start => c.ready = true,
                Wait::Seconds(s) => {
                    *s -= dt;
                    c.ready |= *s <= TIME_EPSILON;
                }
                Wait::Realtime(s) => {
                    *s -= unscaled;
                    c.ready |= *s <= TIME_EPSILON;
                }
                Wait::Frames(n) => {
                    *n = n.saturating_sub(1);
                    c.ready |= *n == 0;
                }
                Wait::Signal { .. } => {}
            }
        }
    }

    /// The next coroutine due in this pass (start order), marked running
    /// and taken out of `ready`: its index.
    pub(crate) fn next_due(&mut self) -> Option<usize> {
        let pass = self.pass;
        let i = self
            .list
            .iter()
            .position(|c| c.ready && c.ran_in != pass && !matches!(c.state, CoState::Running))?;
        let c = &mut self.list[i];
        c.ready = false;
        c.ran_in = pass;
        if matches!(c.wait, Wait::Signal { .. }) {
            self.signal_waiters = self.signal_waiters.saturating_sub(1);
        }
        Some(i)
    }

    /// Wakes the coroutines waiting for `signal` of `script` on `entity`
    /// (they run in the next pass, or later in this one); how many.
    pub(crate) fn signal(&mut self, entity: u64, script: &str, signal: &str) -> usize {
        if self.signal_waiters == 0 {
            return 0;
        }
        let mut n = 0;
        for c in &mut self.list {
            if let Wait::Signal {
                entity: e,
                script: s,
                signal: g,
            } = &c.wait
                && *e == entity
                && &**s == script
                && &**g == signal
                && !c.ready
            {
                c.ready = true;
                n += 1;
            }
        }
        n
    }

    /// Does any coroutine wait for a signal?
    pub(crate) fn waits_for_signals(&self) -> bool {
        self.signal_waiters > 0
    }

    /// The coroutine at `i` suspended at a wait in frame `frame`.
    pub(crate) fn suspend(&mut self, i: usize, wait: Wait, saved: Box<Saved>, frame: u64) {
        let Some(c) = self.list.get_mut(i) else {
            return;
        };
        if c.stopped {
            self.list.remove(i);
            return;
        }
        if matches!(wait, Wait::Signal { .. }) {
            self.signal_waiters += 1;
        }
        c.wait = wait;
        c.state = CoState::Suspended(saved);
        c.waited_in = Some(frame);
    }

    /// The coroutine at `i` runs now, outside the pass order (a hook that
    /// waits): it does not run again in the current pass.
    pub(crate) fn mark_ran(&mut self, i: usize) {
        let pass = self.pass;
        if let Some(c) = self.list.get_mut(i) {
            c.ready = false;
            c.ran_in = pass;
        }
    }

    /// Removes the coroutine at `i` (it finished or failed).
    pub(crate) fn finish(&mut self, i: usize) {
        if i < self.list.len() {
            self.list.remove(i);
        }
    }

    /// Index of the coroutine that is running (or paused in the debugger).
    pub(crate) fn running_index(&self) -> Option<usize> {
        self.list
            .iter()
            .position(|c| matches!(c.state, CoState::Running))
    }
}

/// A coroutine as tools see it ([`Instance::coroutines`](crate::Instance::coroutines)).
#[derive(Clone, Debug, PartialEq)]
pub struct CoroutineInfo {
    /// Its handle id.
    pub id: i64,
    /// The function it started with.
    pub function: String,
    /// The innermost function it is suspended in (`function` unless it
    /// waits inside a call).
    pub at_function: String,
    /// Script path of `at_function`.
    pub path: String,
    /// Line it is suspended at (0 if it has not run yet).
    pub line: u32,
    /// What it waits for.
    pub wait: Wait,
    /// It is running now (or paused in the debugger).
    pub running: bool,
}

/// The outcome of resuming a coroutine.
#[derive(Clone, Debug, PartialEq)]
pub enum CoOutcome {
    /// It waits again.
    Waiting(Wait),
    /// It returned (or was stopped).
    Finished,
}
