//! Per-function timing of script calls ("deep profiling").
//!
//! The engine times each hook it calls, but a slow `on_update` that calls
//! ten helpers does not say which helper is slow. With call profiling on
//! ([`Vm::set_call_profiling`](super::Vm::set_call_profiling)), the
//! interpreter records when every Spark function is entered and left:
//! [`CallRecord`]s that the host turns into nested profiler spans.
//!
//! The recording lives only in the interpreter copy that also serves the
//! debugger (`interpret::<_, true>`), so ordinary calls pay nothing for it:
//! no check, no branch. The price is paid while it is on: calls run in that
//! copy, without the fast loop and without the native-code tier, so a
//! profiled script runs slower than it normally would, and the times show
//! where the interpreter's time goes, relative to each other. The host
//! says so when it shows them.
//!
//! Records are bounded ([`MAX_RECORDS`] between two
//! [`take_records`](CallProfile::take_records)), and calls still open when
//! they are taken (a fault unwound past them, a pause in the debugger)
//! are closed at that moment.

use std::rc::Rc;
use std::time::{Duration, Instant};

/// Records kept between two [`CallProfile::take_records`] at most; later
/// calls are counted in [`CallProfile::dropped`] instead.
pub const MAX_RECORDS: usize = 1 << 20;

/// One finished call of a Spark function.
#[derive(Clone, Debug, PartialEq)]
pub struct CallRecord {
    /// Function name (`update_enemy`, `Player.jump` for methods as
    /// compiled).
    pub function: Rc<str>,
    /// Source file of the function (imported functions keep theirs).
    pub path: Rc<str>,
    /// When it was entered.
    pub start: Instant,
    /// How long it ran, callees included.
    pub duration: Duration,
    /// Call depth: 0 for the function the host called, 1 for what it
    /// called, and so on.
    pub depth: u16,
}

/// The call recorder of a [`Vm`](super::Vm) with call profiling on.
#[derive(Debug, Default)]
pub(crate) struct CallProfile {
    open: Vec<(Rc<str>, Rc<str>, Instant)>,
    records: Vec<CallRecord>,
    dropped: u64,
}

impl CallProfile {
    /// A function was entered.
    #[inline]
    pub(crate) fn enter(&mut self, function: &Rc<str>, path: &Rc<str>) {
        self.open
            .push((Rc::clone(function), Rc::clone(path), Instant::now()));
    }

    /// The innermost open function returned.
    #[inline]
    pub(crate) fn exit(&mut self) {
        let now = Instant::now();
        self.close_one(now);
    }

    fn close_one(&mut self, now: Instant) {
        let Some((function, path, start)) = self.open.pop() else {
            return;
        };
        if self.records.len() >= MAX_RECORDS {
            self.dropped += 1;
            return;
        }
        let depth = u16::try_from(self.open.len()).unwrap_or(u16::MAX);
        self.records.push(CallRecord {
            function,
            path,
            start,
            duration: now.saturating_duration_since(start),
            depth,
        });
    }

    /// A new top-level call starts: calls left open by an earlier one (it
    /// faulted) are closed first.
    pub(crate) fn begin(&mut self) {
        self.close_all();
    }

    fn close_all(&mut self) {
        let now = Instant::now();
        while !self.open.is_empty() {
            self.close_one(now);
        }
    }

    /// The finished calls since the last take, in the order they finished
    /// (callees before their callers). Calls still open are closed now.
    pub(crate) fn take_records(&mut self) -> Vec<CallRecord> {
        self.close_all();
        std::mem::take(&mut self.records)
    }

    /// Calls not recorded because [`MAX_RECORDS`] was reached.
    pub(crate) fn dropped(&self) -> u64 {
        self.dropped
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn nested_calls_close_in_order_and_open_ones_close_on_take() {
        let mut p = CallProfile::default();
        let (a, b, file): (Rc<str>, Rc<str>, Rc<str>) = ("a".into(), "b".into(), "x.spk".into());
        p.enter(&a, &file);
        p.enter(&b, &file);
        p.exit();
        p.enter(&b, &file);
        let records = p.take_records();
        let names: Vec<(&str, u16)> = records.iter().map(|r| (&*r.function, r.depth)).collect();
        assert_eq!(names, [("b", 1), ("b", 1), ("a", 0)]);
        assert!(records[2].duration >= records[0].duration);
        assert!(p.take_records().is_empty());
        // A faulted call's frames are closed when the next one begins.
        p.enter(&a, &file);
        p.begin();
        assert_eq!(p.take_records().len(), 1);
        p.exit();
        assert!(p.take_records().is_empty(), "nothing open: no record");
    }
}
