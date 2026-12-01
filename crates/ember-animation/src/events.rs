//! Animation events: named markers in clip time that fire when playback crosses them.
//!
//! Gameplay uses events for footsteps, hit frames and sound cues, so they must fire *exactly
//! once per crossing*: a frame that skips over several markers (or several whole loops) fires
//! every one of them in playback order, and a marker exactly at a frame boundary fires in only
//! one of the two frames. The playback window is half-open on its far end (`[from, to)` when
//! playing forward, `(to, from]` backward), except that a non-looping clip reaching its end (or
//! its start, in reverse) includes markers exactly at that end.

/// Upper bound on the events reported by a single [`crossed_events`] call, so a huge time
/// step on a short looping clip cannot flood the game with millions of events.
pub const MAX_EVENTS_PER_STEP: usize = 1024;

/// A named marker in clip time.
#[derive(Clone, Debug, PartialEq)]
pub struct EventMarker {
    /// Time in seconds from the start of the clip.
    pub time: f32,
    /// Name passed to the event hook.
    pub name: String,
}

/// Appends to `out` the indices of the `markers` crossed when playback of a clip of
/// `duration` seconds moves from `from` by `delta` seconds (negative when playing in
/// reverse), in the order they are crossed.
///
/// `from` must already be a clip time (wrapped or clamped into `[0, duration]`). Markers
/// outside `[0, duration]` are clamped into it; in a looping clip a marker at `duration` is
/// the same instant as one at 0. Returns `false` when [`MAX_EVENTS_PER_STEP`] cut the list
/// short.
pub fn crossed_events(
    markers: &[EventMarker],
    from: f32,
    delta: f32,
    duration: f32,
    looping: bool,
    out: &mut Vec<usize>,
) -> bool {
    if markers.is_empty() {
        return true;
    }
    let order = marker_order(markers, duration, looping);
    crossed_ordered(&order, from, delta, duration, looping, out)
}

/// The markers' effective times and indices, sorted by time (equal times keep declaration
/// order): non-finite times count as 0, times are clamped into `[0, duration]` and, when
/// `looping`, a marker at `duration` becomes 0. Cache this per clip and pass it to
/// [`crossed_ordered`] to detect crossings without allocating.
#[must_use]
pub fn marker_order(markers: &[EventMarker], duration: f32, looping: bool) -> Vec<(f32, usize)> {
    let duration = if duration.is_finite() {
        duration.max(0.0)
    } else {
        0.0
    };
    let mut order: Vec<(f32, usize)> = markers
        .iter()
        .enumerate()
        .map(|(i, m)| {
            let t = if m.time.is_finite() { m.time } else { 0.0 };
            let t = t.clamp(0.0, duration);
            (if looping && t >= duration { 0.0 } else { t }, i)
        })
        .collect();
    order.sort_by(|a, b| a.0.total_cmp(&b.0));
    order
}

/// [`crossed_events`] for markers already prepared by [`marker_order`] (with the same
/// `duration` and `looping`); appends the crossed marker indices to `out`.
pub fn crossed_ordered(
    order: &[(f32, usize)],
    from: f32,
    delta: f32,
    duration: f32,
    looping: bool,
    out: &mut Vec<usize>,
) -> bool {
    if order.is_empty()
        || delta == 0.0
        || !delta.is_finite()
        || !from.is_finite()
        || !duration.is_finite()
        || duration <= 0.0
    {
        return true;
    }
    let start_len = out.len();
    let emit = |out: &mut Vec<usize>, index: usize| -> bool {
        if out.len() - start_len >= MAX_EVENTS_PER_STEP {
            return false;
        }
        out.push(index);
        true
    };
    let forward = delta > 0.0;
    if !looping {
        let from = from.clamp(0.0, duration);
        let end = from + delta;
        // (lo, hi, lo inclusive, hi inclusive)
        let (lo, hi, lo_in, hi_in) = if forward {
            if from >= duration {
                return true;
            }
            if end >= duration {
                (from, duration, true, true)
            } else {
                (from, end, true, false)
            }
        } else {
            if from <= 0.0 {
                return true;
            }
            if end <= 0.0 {
                (0.0, from, true, true)
            } else {
                (end, from, false, true)
            }
        };
        let inside = |t: f32| (t > lo || (lo_in && t == lo)) && (t < hi || (hi_in && t == hi));
        let hits = order.iter().filter(|(t, _)| inside(*t)).map(|&(_, i)| i);
        if forward {
            for i in hits {
                if !emit(out, i) {
                    return false;
                }
            }
        } else {
            for i in hits.collect::<Vec<_>>().into_iter().rev() {
                if !emit(out, i) {
                    return false;
                }
            }
        }
        return true;
    }
    // Looping: enumerate marker instances on the unwrapped timeline. The window is
    // `[from, from + delta)` forward and `(from + delta, from]` backward, so consecutive
    // steps (whose `from` is the previous wrapped end) tile the timeline without overlap.
    let from = if from >= duration { 0.0 } else { from.max(0.0) };
    let end = from + delta;
    let (lo, hi) = if forward { (from, end) } else { (end, from) };
    let first_lap = (lo / duration).floor() as i64;
    let last_lap = (hi / duration).floor() as i64;
    for k in 0..=(last_lap - first_lap).max(0) {
        let lap = if forward { first_lap + k } else { last_lap - k };
        let base = lap as f32 * duration;
        let mut visit = |&(t, i): &(f32, usize)| -> bool {
            let instance = base + t;
            let hit = if forward {
                instance >= lo && instance < hi
            } else {
                instance > lo && instance <= hi
            };
            !hit || emit(out, i)
        };
        let complete = if forward {
            order.iter().all(&mut visit)
        } else {
            order.iter().rev().all(&mut visit)
        };
        if !complete {
            return false;
        }
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    fn markers(times: &[(f32, &str)]) -> Vec<EventMarker> {
        times
            .iter()
            .map(|&(time, name)| EventMarker {
                time,
                name: name.to_owned(),
            })
            .collect()
    }

    fn names(m: &[EventMarker], from: f32, delta: f32, looping: bool) -> Vec<String> {
        let mut out = Vec::new();
        crossed_events(m, from, delta, 2.0, looping, &mut out);
        out.iter().map(|&i| m[i].name.clone()).collect()
    }

    #[test]
    fn fires_once_per_crossing_with_small_steps() {
        let m = markers(&[(0.0, "start"), (0.5, "a"), (1.0, "b"), (2.0, "end")]);
        // Step through two loops in 0.1 s steps (accumulating like a player does).
        let mut t = 0.0f32;
        let mut fired = Vec::new();
        for _ in 0..39 {
            let mut out = Vec::new();
            crossed_events(&m, t, 0.1, 2.0, true, &mut out);
            fired.extend(out.iter().map(|&i| m[i].name.as_str()));
            t = crate::clip::wrap_time(t + 0.1, 2.0, true);
        }
        let count = |n: &str| fired.iter().filter(|f| **f == n).count();
        // 3.9 s over a 2 s loop: every marker is crossed twice ("end" aliases "start").
        assert_eq!(count("a"), 2, "{fired:?}");
        assert_eq!(count("b"), 2, "{fired:?}");
        assert_eq!(count("start") + count("end"), 4, "{fired:?}");
    }

    #[test]
    fn large_steps_fire_every_skipped_marker_in_order() {
        let m = markers(&[(1.5, "late"), (0.25, "early"), (1.0, "mid")]);
        assert_eq!(names(&m, 0.0, 1.9, false), ["early", "mid", "late"]);
        // Wrapping twice in one step: every marker of every lap, in order.
        assert_eq!(
            names(&m, 1.2, 4.5, true),
            ["late", "early", "mid", "late", "early", "mid", "late"]
        );
    }

    #[test]
    fn boundaries_are_half_open() {
        let m = markers(&[(1.0, "x")]);
        // Ending exactly on the marker does not fire; starting on it does.
        assert!(names(&m, 0.0, 1.0, false).is_empty());
        assert_eq!(names(&m, 1.0, 0.5, false), ["x"]);
        // Non-looping clips include markers at the very end when they reach it, once.
        let end = markers(&[(2.0, "end")]);
        assert_eq!(names(&end, 1.5, 0.5, false), ["end"]);
        assert_eq!(names(&end, 1.5, 9.0, false), ["end"]);
        assert!(names(&end, 2.0, 0.5, false).is_empty(), "already finished");
    }

    #[test]
    fn reverse_playback() {
        let m = markers(&[(0.0, "zero"), (0.5, "a"), (1.5, "b")]);
        assert_eq!(names(&m, 1.8, -1.5, false), ["b", "a"]);
        assert_eq!(names(&m, 1.8, -5.0, false), ["b", "a", "zero"]);
        assert!(names(&m, 0.0, -1.0, false).is_empty());
        // Looping backwards wraps from 0 to the end.
        assert_eq!(names(&m, 0.6, -1.2, true), ["a", "zero", "b"]);
        // Arriving exactly at 0 does not fire "zero" yet (half-open); leaving it does, once.
        assert_eq!(names(&m, 0.6, -0.6, true), ["a"]);
        assert_eq!(names(&m, 0.0, -0.1, true), ["zero"]);
    }

    #[test]
    fn degenerate_input_is_ignored_or_bounded() {
        let m = markers(&[(0.5, "a"), (f32::NAN, "nan"), (-4.0, "neg"), (99.0, "big")]);
        assert!(names(&m, 0.0, 0.0, true).is_empty());
        assert!(names(&m, 0.0, f32::NAN, true).is_empty());
        let mut out = Vec::new();
        assert!(crossed_events(&m, 0.0, 1.0, 0.0, true, &mut out));
        assert!(out.is_empty());
        // NaN and negative markers clamp to 0, oversized ones to the end (0 when looping).
        let fired = names(&m, 0.0, 1.0, true);
        assert_eq!(fired.len(), 4, "{fired:?}");
        // A huge step on a looping clip is capped.
        let mut out = Vec::new();
        let complete = crossed_events(&m, 0.0, 1.0e6, 2.0, true, &mut out);
        assert!(!complete);
        assert_eq!(out.len(), MAX_EVENTS_PER_STEP);
    }
}
