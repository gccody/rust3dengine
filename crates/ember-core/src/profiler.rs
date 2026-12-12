//! A frame profiler: where did the time of each frame go?
//!
//! Performance work starts with measurement, and a game engine needs it
//! per frame: averages hide the hitch that makes a game feel bad, and a
//! sampling profiler cannot say which frame a sample belonged to. This
//! module records named, nested CPU scopes, the GPU time of the renderer's
//! pass groups and per-frame counters (draw calls, triangles) for a window
//! of frames, then reports them two ways:
//!
//! * [`Capture::summary`] / [`Capture::summary_text`]: per scope, its
//!   average, median, 95th percentile and worst time per frame, the numbers
//!   to compare before and after a change;
//! * [`Capture::chrome_trace`]: a Chrome trace event file, which
//!   <https://ui.perfetto.dev> (or `chrome://tracing`) shows as a timeline,
//!   frame by frame, with the GPU passes on their own track.
//!
//! It is off by default and then costs one relaxed atomic load per scope,
//! so instrumentation stays in shipped builds. While on, a scope costs two
//! clock reads and a short mutex hold; captures are bounded
//! ([`MAX_FRAMES`]) so a forgotten capture cannot grow without limit.
//!
//! ```
//! use ember_core::profiler;
//! profiler::start(100);
//! for _ in 0..3 {
//!     let _frame = profiler::scope("frame");
//!     {
//!         let _s = profiler::scope("physics");
//!     }
//!     drop(_frame);
//!     profiler::end_frame();
//! }
//! let capture = profiler::stop().expect("a capture was running");
//! assert_eq!(capture.frames().len(), 3);
//! assert!(capture.summary().iter().any(|s| s.name == "physics"));
//! ```
//!
//! The engine instruments the frame loop of `ember-player` (simulation
//! steps, scripts, physics, animation, scene extraction, renderer prepare /
//! encode / submit, HUD, acquire and present). Start a capture with
//! `EMBER_PROFILE=<trace.json>` when running the player, or with the
//! editor's `profiler.start` / `profiler.stop` RPC methods.
//!
//! The editor's Profiler window watches a capture while it runs: a
//! *rolling* capture ([`start_rolling`]) keeps only the latest frames, and
//! [`poll`] hands out the frames that ended since the last look. Script
//! scopes are named at run time (`scripts/player.spk::on_update`), so their
//! names are interned ([`intern`]) into a bounded set of `'static` strings.
//! [`set_deep`] asks the script runtime for per-function timing, recorded
//! as spans nested under the hook that ran them ([`record_nested_span`]).

use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use serde::Serialize;

/// The most frames one capture keeps; recording stops when it is full.
pub const MAX_FRAMES: usize = 100_000;

/// Scopes kept per capture at most (beyond it, scopes are dropped and the
/// capture says so).
const MAX_SPANS: usize = 4_000_000;

static ENABLED: AtomicBool = AtomicBool::new(false);
static DEEP: AtomicBool = AtomicBool::new(false);
static STATE: Mutex<Option<Recorder>> = Mutex::new(None);
static NEXT_CAPTURE: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);

/// Distinct names [`intern`] keeps at most; later new names share
/// [`OVERFLOW_NAME`].
pub const MAX_INTERNED: usize = 16_384;
/// Longest name [`intern`] keeps (longer ones are cut at a character
/// boundary).
pub const MAX_NAME_LEN: usize = 256;
/// The name of scopes whose own name did not fit in the interned set.
pub const OVERFLOW_NAME: &str = "(other)";

static NAMES: Mutex<Option<std::collections::HashSet<&'static str>>> = Mutex::new(None);

/// A `'static` copy of a scope name made at run time (a script path and
/// function). Each distinct name is allocated once and kept for the rest
/// of the process (at most [`MAX_INTERNED`] of them, each at most
/// [`MAX_NAME_LEN`] bytes, so the memory is bounded); callers that run per
/// frame should cache the result.
pub fn intern(name: &str) -> &'static str {
    let mut cut = name.len().min(MAX_NAME_LEN);
    while !name.is_char_boundary(cut) {
        cut -= 1;
    }
    let name = &name[..cut];
    let mut guard = NAMES
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let set = guard.get_or_insert_with(std::collections::HashSet::new);
    if let Some(found) = set.get(name) {
        return found;
    }
    if set.len() >= MAX_INTERNED {
        return OVERFLOW_NAME;
    }
    let leaked: &'static str = Box::leak(name.to_owned().into_boxed_str());
    set.insert(leaked);
    leaked
}

/// Asks for per-function script timing ("deep profiling") while a capture
/// runs. The script runtime then records every Spark function call as a
/// span nested under its hook; scripts run slower while it is on (see
/// `spark::Vm::set_call_profiling`).
pub fn set_deep(on: bool) {
    DEEP.store(on, Ordering::Relaxed);
}

/// Is per-function script timing asked for and a capture running?
#[inline]
pub fn is_deep() -> bool {
    is_enabled() && DEEP.load(Ordering::Relaxed)
}

thread_local! {
    static DEPTH: std::cell::Cell<u16> = const { std::cell::Cell::new(0) };
    static THREAD: std::cell::Cell<u32> = const { std::cell::Cell::new(u32::MAX) };
}

/// One finished CPU scope.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Span {
    /// Scope name.
    pub name: &'static str,
    /// Start, in microseconds since the capture began.
    pub start_us: f64,
    /// Duration in microseconds.
    pub dur_us: f64,
    /// Nesting depth on its thread (0: outermost).
    pub depth: u16,
    /// Small per-capture thread number (0: the first thread that recorded).
    pub thread: u32,
    /// The entity the scope ran for (a script hook's entity, see
    /// [`entity_scope`]); 0 when it is not about one entity.
    #[serde(skip_serializing_if = "is_zero")]
    pub entity: u64,
}

fn is_zero(v: &u64) -> bool {
    *v == 0
}

/// One recorded frame.
#[derive(Clone, Debug, Default, PartialEq, Serialize)]
pub struct Frame {
    /// Number of the frame in its capture (0: the first frame recorded),
    /// counting frames a rolling capture has since forgotten.
    pub index: u64,
    /// Start, in microseconds since the capture began (the end of the
    /// previous frame).
    pub start_us: f64,
    /// Frame time (from the previous [`end_frame`]) in microseconds.
    pub dur_us: f64,
    /// The scopes that finished during this frame.
    pub spans: Vec<Span>,
    /// GPU time per pass group in milliseconds, as reported during this
    /// frame (GPU timings arrive a frame or two after the frame they
    /// measured).
    pub gpu: Vec<(&'static str, f32)>,
    /// Counters reported during this frame (draw calls, triangles...).
    pub counters: Vec<(&'static str, f64)>,
}

#[derive(Debug)]
struct Recorder {
    /// Identifies the capture for [`poll`].
    id: u64,
    origin: Instant,
    frame_start: Instant,
    max_frames: usize,
    /// Keep recording when full, forgetting the oldest frame.
    rolling: bool,
    frames: std::collections::VecDeque<Frame>,
    /// Frames ended so far (including forgotten ones).
    ended: u64,
    current: Frame,
    spans: usize,
    dropped: u64,
    threads: Vec<std::thread::ThreadId>,
}

impl Recorder {
    fn us(&self, t: Instant) -> f64 {
        t.saturating_duration_since(self.origin).as_secs_f64() * 1e6
    }

    fn thread_number(&mut self) -> u32 {
        THREAD.with(|cell| {
            let cached = cell.get();
            let id = std::thread::current().id();
            if (cached as usize) < self.threads.len() && self.threads[cached as usize] == id {
                return cached;
            }
            let n = match self.threads.iter().position(|t| *t == id) {
                Some(n) => n as u32,
                None => {
                    self.threads.push(id);
                    (self.threads.len() - 1) as u32
                }
            };
            cell.set(n);
            n
        })
    }

    fn push(&mut self, name: &'static str, start: Instant, dur: Duration, depth: u16, entity: u64) {
        if self.spans >= MAX_SPANS {
            self.dropped += 1;
            return;
        }
        let thread = self.thread_number();
        let span = Span {
            name,
            start_us: self.us(start),
            dur_us: dur.as_secs_f64() * 1e6,
            depth,
            thread,
            entity,
        };
        self.current.spans.push(span);
        self.spans += 1;
    }
}

/// Is a capture running? Instrumentation that does more than open a
/// [`scope`] (e.g. formatting a name) should check this first.
#[inline]
pub fn is_enabled() -> bool {
    ENABLED.load(Ordering::Relaxed)
}

fn with_recorder<R>(f: impl FnOnce(&mut Recorder) -> R) -> Option<R> {
    let mut guard = STATE
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    guard.as_mut().map(f)
}

/// Starts a capture of at most `max_frames` frames (clamped to
/// 1..=[`MAX_FRAMES`]), discarding one already running. Recording stops
/// when it is full.
pub fn start(max_frames: usize) {
    begin(max_frames, false);
}

/// Starts a capture that keeps the latest `keep` frames (clamped to
/// 1..=[`MAX_FRAMES`]) and records until stopped, forgetting the oldest
/// frame for each new one; discards a capture already running.
pub fn start_rolling(keep: usize) {
    begin(keep, true);
}

fn begin(max_frames: usize, rolling: bool) {
    let now = Instant::now();
    let mut guard = STATE
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    *guard = Some(Recorder {
        id: NEXT_CAPTURE.fetch_add(1, Ordering::Relaxed),
        origin: now,
        frame_start: now,
        max_frames: max_frames.clamp(1, MAX_FRAMES),
        rolling,
        frames: std::collections::VecDeque::new(),
        ended: 0,
        current: Frame::default(),
        spans: 0,
        dropped: 0,
        // The thread that starts the capture is the main one (0), whichever
        // finishes a scope first.
        threads: vec![std::thread::current().id()],
    });
    ENABLED.store(true, Ordering::Relaxed);
}

/// Where a reader of the running capture is (see [`poll`]).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Cursor {
    capture: u64,
    next: u64,
}

/// What [`poll`] found.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Polled {
    /// A different capture than at the last poll is running (the reader's
    /// earlier frames belong to another one).
    pub restarted: bool,
    /// The frames that ended since the last poll, oldest first (cloned:
    /// the capture keeps them).
    pub frames: Vec<Frame>,
}

/// The frames of the running capture that ended since `cursor` last
/// looked (all frames it still keeps, for a capture the cursor has not
/// seen), advancing the cursor. Nothing when no capture runs.
pub fn poll(cursor: &mut Cursor) -> Polled {
    if !is_enabled() {
        return Polled::default();
    }
    with_recorder(|r| {
        let restarted = cursor.capture != r.id;
        if restarted {
            *cursor = Cursor {
                capture: r.id,
                next: 0,
            };
        }
        let first_kept = r.ended - r.frames.len() as u64;
        let skip = cursor.next.saturating_sub(first_kept) as usize;
        let frames: Vec<Frame> = r.frames.iter().skip(skip).cloned().collect();
        cursor.next = r.ended;
        Polled { restarted, frames }
    })
    .unwrap_or_default()
}

/// The running capture's thread count so far (0 when none runs).
pub fn threads_recorded() -> u32 {
    with_recorder(|r| r.threads.len() as u32).unwrap_or(0)
}

/// Stops the capture and returns it (`None` when none was running). The
/// frame in progress is not included.
pub fn stop() -> Option<Capture> {
    ENABLED.store(false, Ordering::Relaxed);
    let mut guard = STATE
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    guard.take().map(|r| Capture {
        frames: r.frames.into(),
        dropped_spans: r.dropped,
        threads: r.threads.len().max(1) as u32,
    })
}

/// Frames recorded so far by the running capture (0 when none runs).
pub fn frames_recorded() -> usize {
    with_recorder(|r| r.frames.len()).unwrap_or(0)
}

/// Is the running capture full (it recorded the frames it was started
/// for)? `false` when none runs, and always for a rolling capture.
pub fn is_full() -> bool {
    with_recorder(|r| !r.rolling && r.frames.len() >= r.max_frames).unwrap_or(false)
}

/// Ends the current frame. The frame loop calls it once per frame, after
/// presenting.
pub fn end_frame() {
    if !is_enabled() {
        return;
    }
    let now = Instant::now();
    with_recorder(|r| {
        if r.frames.len() >= r.max_frames {
            if !r.rolling {
                r.current = Frame::default();
                return;
            }
            if let Some(old) = r.frames.pop_front() {
                r.spans = r.spans.saturating_sub(old.spans.len());
            }
        }
        let mut frame = std::mem::take(&mut r.current);
        frame.index = r.ended;
        frame.start_us = r.us(r.frame_start);
        frame.dur_us = now.saturating_duration_since(r.frame_start).as_secs_f64() * 1e6;
        r.frame_start = now;
        r.frames.push_back(frame);
        r.ended += 1;
    });
}

/// Records the GPU time of pass groups (milliseconds) for the current frame.
pub fn record_gpu(passes: impl IntoIterator<Item = (&'static str, f32)>) {
    if !is_enabled() {
        return;
    }
    with_recorder(|r| r.current.gpu.extend(passes));
}

/// Records a counter value (e.g. draw calls) for the current frame.
pub fn record_counter(name: &'static str, value: f64) {
    if !is_enabled() {
        return;
    }
    with_recorder(|r| r.current.counters.push((name, value)));
}

/// Records a span measured elsewhere (e.g. by a crate that cannot depend
/// on this one), nested one level below the scope open on this thread.
pub fn record_span(name: &'static str, start: Instant, duration: Duration) {
    if !is_enabled() {
        return;
    }
    let depth = DEPTH.with(std::cell::Cell::get);
    with_recorder(|r| r.push(name, start, duration, depth, 0));
}

/// Records a span measured elsewhere `below` levels deeper than the
/// innermost scope open on this thread would nest it (0: like
/// [`record_span`]). The script runtime records the functions a hook
/// called this way, while the hook's own scope is still open.
pub fn record_nested_span(name: &'static str, start: Instant, duration: Duration, below: u16) {
    if !is_enabled() {
        return;
    }
    let depth = DEPTH.with(std::cell::Cell::get).saturating_add(below);
    with_recorder(|r| r.push(name, start, duration, depth, 0));
}

/// Times the enclosing block: the returned guard records a span named
/// `name` when it is dropped. Free while no capture runs.
#[inline]
#[must_use = "the scope ends when this guard is dropped"]
pub fn scope(name: &'static str) -> Scope {
    entity_scope(name, 0)
}

/// [`scope`] for work done for one entity (a script hook), so a profiler
/// can break a scope's time down by entity (`entity` 0: none).
#[inline]
#[must_use = "the scope ends when this guard is dropped"]
pub fn entity_scope(name: &'static str, entity: u64) -> Scope {
    if !is_enabled() {
        return Scope { open: None };
    }
    let depth = DEPTH.with(|d| {
        let v = d.get();
        d.set(v.saturating_add(1));
        v
    });
    Scope {
        open: Some((name, Instant::now(), depth, entity)),
    }
}

/// Guard returned by [`scope`].
#[derive(Debug)]
pub struct Scope {
    open: Option<(&'static str, Instant, u16, u64)>,
}

impl Drop for Scope {
    fn drop(&mut self) {
        if let Some((name, start, depth, entity)) = self.open.take() {
            let dur = start.elapsed();
            DEPTH.with(|d| d.set(depth));
            if is_enabled() {
                with_recorder(|r| r.push(name, start, dur, depth, entity));
            }
        }
    }
}

/// Statistics of one scope (or GPU pass, or counter) over a capture,
/// computed from its total per frame.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct ScopeStats {
    /// Scope name; GPU pass groups are prefixed `gpu: `, counters `count: `.
    pub name: String,
    /// Frames in which it appeared.
    pub frames: usize,
    /// Average number of times it ran per frame it appeared in.
    pub calls_per_frame: f64,
    /// Average per frame (over the frames it appeared in), in milliseconds
    /// (counters: the value).
    pub avg: f64,
    /// Median per frame.
    pub p50: f64,
    /// 95th percentile per frame.
    pub p95: f64,
    /// Worst frame.
    pub max: f64,
}

/// A finished capture (see [`stop`]).
#[derive(Clone, Debug, Default, PartialEq, Serialize)]
pub struct Capture {
    frames: Vec<Frame>,
    dropped_spans: u64,
    threads: u32,
}

fn stats(name: String, mut values: Vec<f64>, calls: usize) -> ScopeStats {
    values.sort_by(f64::total_cmp);
    let n = values.len();
    let pick = |p: f64| values[((n as f64 * p) as usize).min(n - 1)];
    ScopeStats {
        name,
        frames: n,
        calls_per_frame: calls as f64 / n as f64,
        avg: values.iter().sum::<f64>() / n as f64,
        p50: pick(0.5),
        p95: pick(0.95),
        max: values[n - 1],
    }
}

impl Capture {
    /// A capture of frames collected elsewhere (e.g. by [`poll`]), to
    /// summarise or export them.
    pub fn from_frames(frames: Vec<Frame>) -> Self {
        let threads = frames
            .iter()
            .flat_map(|f| f.spans.iter().map(|s| s.thread + 1))
            .max()
            .unwrap_or(1);
        Self {
            frames,
            dropped_spans: 0,
            threads,
        }
    }

    /// The recorded frames, oldest first.
    pub fn frames(&self) -> &[Frame] {
        &self.frames
    }

    /// Scopes dropped because the capture hit its span limit.
    pub fn dropped_spans(&self) -> u64 {
        self.dropped_spans
    }

    /// Drops the first `n` frames (warm-up: shader compilation, uploads).
    pub fn skip_frames(&mut self, n: usize) {
        self.frames.drain(..n.min(self.frames.len()));
    }

    /// Per-scope statistics in milliseconds, frame time first, then CPU
    /// scopes in the order they first appeared, then GPU pass groups and
    /// counters. A scope's time per frame is the sum of all its runs in
    /// that frame (nested runs of the same name count once per run).
    pub fn summary(&self) -> Vec<ScopeStats> {
        let mut out = Vec::new();
        if self.frames.is_empty() {
            return out;
        }
        out.push(stats(
            "frame".to_owned(),
            self.frames.iter().map(|f| f.dur_us / 1000.0).collect(),
            self.frames.len(),
        ));
        // name -> (per-frame totals, calls), names in first-appearance order.
        let mut order: Vec<String> = Vec::new();
        let mut table: std::collections::HashMap<String, (Vec<f64>, usize)> =
            std::collections::HashMap::new();
        for frame in &self.frames {
            let mut per_frame: Vec<(String, f64)> = Vec::new();
            let mut spans: Vec<&Span> = frame.spans.iter().collect();
            // Completion order lists children before their parents. A child
            // can start in the parent's clock tick (Windows' timer is coarse):
            // the parent still comes first.
            spans.sort_by(|a, b| {
                a.start_us
                    .total_cmp(&b.start_us)
                    .then(a.depth.cmp(&b.depth))
            });
            per_frame.extend(spans.iter().map(|s| (s.name.to_owned(), s.dur_us / 1000.0)));
            per_frame.extend(
                frame
                    .gpu
                    .iter()
                    .map(|(name, ms)| (format!("gpu: {name}"), f64::from(*ms))),
            );
            if !frame.gpu.is_empty() {
                let total: f32 = frame.gpu.iter().map(|g| g.1).sum();
                per_frame.push(("gpu: total".to_owned(), f64::from(total)));
            }
            per_frame.extend(
                frame
                    .counters
                    .iter()
                    .map(|(name, v)| (format!("count: {name}"), *v)),
            );
            let mut totals: std::collections::BTreeMap<&str, (f64, usize)> =
                std::collections::BTreeMap::new();
            for (name, v) in &per_frame {
                if !table.contains_key(name) && !totals.contains_key(name.as_str()) {
                    order.push(name.clone());
                }
                let e = totals.entry(name).or_insert((0.0, 0));
                e.0 += v;
                e.1 += 1;
            }
            for (name, (total, calls)) in totals {
                let e = table.entry(name.to_owned()).or_default();
                e.0.push(total);
                e.1 += calls;
            }
        }
        let rank = |n: &str| {
            if n.starts_with("gpu: ") {
                1
            } else if n.starts_with("count: ") {
                2
            } else {
                0
            }
        };
        order.sort_by_key(|n| rank(n));
        for name in order {
            if let Some((values, calls)) = table.remove(&name) {
                out.push(stats(name, values, calls));
            }
        }
        out
    }

    /// [`Self::summary`] as an aligned text table.
    pub fn summary_text(&self) -> String {
        use std::fmt::Write;
        let rows = self.summary();
        let width = rows.iter().map(|r| r.name.len()).max().unwrap_or(5).max(5);
        let mut s = String::new();
        let _ = writeln!(
            s,
            "{:width$}  {:>7}  {:>9}  {:>9}  {:>9}  {:>9}",
            "scope", "calls", "avg ms", "p50 ms", "p95 ms", "max ms"
        );
        for r in rows {
            let calls = if r.name.starts_with("count: ") {
                String::new()
            } else {
                format!("{:.1}", r.calls_per_frame)
            };
            let _ = writeln!(
                s,
                "{:width$}  {calls:>7}  {:>9.3}  {:>9.3}  {:>9.3}  {:>9.3}",
                r.name, r.avg, r.p50, r.p95, r.max
            );
        }
        if self.dropped_spans > 0 {
            let _ = writeln!(s, "({} scopes dropped: span limit)", self.dropped_spans);
        }
        s
    }

    /// The capture in Chrome's trace event format (open it in
    /// <https://ui.perfetto.dev>): CPU scopes per thread, frames on their
    /// own track, GPU pass groups laid end to end from the start of the
    /// frame they were reported in, and counters.
    pub fn chrome_trace(&self) -> serde_json::Value {
        use serde_json::json;
        const PID: u32 = 1;
        let frame_tid = self.threads + 1;
        let gpu_tid = self.threads + 2;
        let mut events = vec![
            json!({"ph": "M", "name": "process_name", "pid": PID, "args": {"name": "Ember"}}),
            json!({"ph": "M", "name": "thread_name", "pid": PID, "tid": frame_tid, "args": {"name": "Frames"}}),
            json!({"ph": "M", "name": "thread_name", "pid": PID, "tid": gpu_tid, "args": {"name": "GPU (reported)"}}),
        ];
        for t in 0..self.threads {
            let name = if t == 0 {
                "Main".to_owned()
            } else {
                format!("Thread {t}")
            };
            events.push(json!({"ph": "M", "name": "thread_name", "pid": PID, "tid": t, "args": {"name": name}}));
        }
        for frame in &self.frames {
            events.push(json!({
                "ph": "X", "name": format!("frame {}", frame.index), "pid": PID, "tid": frame_tid,
                "ts": frame.start_us, "dur": frame.dur_us,
            }));
            for s in &frame.spans {
                events.push(json!({
                    "ph": "X", "name": s.name, "pid": PID, "tid": s.thread,
                    "ts": s.start_us, "dur": s.dur_us,
                }));
            }
            let mut t = frame.start_us;
            for (name, ms) in &frame.gpu {
                let dur = f64::from(*ms) * 1000.0;
                events.push(json!({
                    "ph": "X", "name": name, "pid": PID, "tid": gpu_tid, "ts": t, "dur": dur,
                }));
                t += dur;
            }
            for (name, v) in &frame.counters {
                events.push(json!({
                    "ph": "C", "name": name, "pid": PID, "ts": frame.start_us, "args": {"value": v},
                }));
            }
        }
        json!({"traceEvents": events, "displayTimeUnit": "ms"})
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // The profiler is process-global; tests that start captures share one
    // lock so they do not see each other's frames.
    static SERIAL: Mutex<()> = Mutex::new(());

    fn serial() -> std::sync::MutexGuard<'static, ()> {
        SERIAL
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    #[test]
    fn disabled_scopes_record_nothing() {
        let _g = serial();
        assert!(stop().is_none() || !is_enabled());
        {
            let _s = scope("ignored");
        }
        end_frame();
        assert_eq!(frames_recorded(), 0);
        assert!(stop().is_none());
    }

    #[test]
    fn nested_scopes_frames_gpu_and_counters() {
        let _g = serial();
        start(10);
        for i in 0..4 {
            {
                let _outer = scope("update");
                for _ in 0..2 {
                    let _inner = scope("script");
                    std::hint::black_box(i);
                }
            }
            record_gpu([("Shadows", 0.5), ("Opaque", 0.25)]);
            record_counter("draws", 100.0 + f64::from(i));
            record_span("submit", Instant::now(), Duration::from_micros(250));
            end_frame();
        }
        let capture = stop().unwrap();
        assert!(!is_enabled());
        assert_eq!(capture.frames().len(), 4);
        let f = &capture.frames()[1];
        let update = f.spans.iter().find(|s| s.name == "update").unwrap();
        let script = f.spans.iter().find(|s| s.name == "script").unwrap();
        assert_eq!(update.depth, 0);
        assert_eq!(script.depth, 1);
        assert!(script.start_us >= update.start_us);
        assert!(script.start_us + script.dur_us <= update.start_us + update.dur_us + 1e-3);
        assert!(f.start_us + f.dur_us <= capture.frames()[2].start_us + 1e-3);

        let summary = capture.summary();
        let names: Vec<&str> = summary.iter().map(|s| s.name.as_str()).collect();
        assert_eq!(names[0], "frame");
        assert!(
            names.iter().position(|n| *n == "update") < names.iter().position(|n| *n == "script")
        );
        let script = summary.iter().find(|s| s.name == "script").unwrap();
        assert_eq!(script.frames, 4);
        assert!((script.calls_per_frame - 2.0).abs() < 1e-9);
        let gpu = summary.iter().find(|s| s.name == "gpu: total").unwrap();
        assert!((gpu.avg - 0.75).abs() < 1e-6);
        let submit = summary.iter().find(|s| s.name == "submit").unwrap();
        assert!((submit.avg - 0.25).abs() < 1e-6);
        let draws = summary.iter().find(|s| s.name == "count: draws").unwrap();
        assert!((draws.avg - 101.5).abs() < 1e-9);
        assert_eq!(draws.max, 103.0);
        assert!(capture.summary_text().contains("gpu: Shadows"));

        let trace = capture.chrome_trace();
        let events = trace["traceEvents"].as_array().unwrap();
        assert!(
            events
                .iter()
                .any(|e| e["name"] == "script" && e["ph"] == "X")
        );
        assert!(
            events
                .iter()
                .any(|e| e["name"] == "Shadows" && e["ph"] == "X")
        );
        assert!(
            events
                .iter()
                .any(|e| e["name"] == "draws" && e["ph"] == "C")
        );
        assert!(events.iter().any(|e| e["name"] == "frame 3"));
    }

    #[test]
    fn captures_stop_at_their_frame_limit_and_skip_warmup() {
        let _g = serial();
        start(3);
        for _ in 0..5 {
            let _s = scope("work");
            drop(_s);
            end_frame();
        }
        assert!(is_full());
        let mut capture = stop().unwrap();
        assert_eq!(capture.frames().len(), 3);
        capture.skip_frames(2);
        assert_eq!(capture.frames().len(), 1);
        capture.skip_frames(10);
        assert!(capture.summary().is_empty());
    }

    #[test]
    fn other_threads_get_their_own_track() {
        let _g = serial();
        start(5);
        std::thread::scope(|s| {
            s.spawn(|| {
                let _s = scope("worker");
            });
        });
        {
            let _s = scope("main");
        }
        end_frame();
        let capture = stop().unwrap();
        let spans = &capture.frames()[0].spans;
        let worker = spans.iter().find(|s| s.name == "worker").unwrap();
        let main = spans.iter().find(|s| s.name == "main").unwrap();
        assert_ne!(worker.thread, main.thread);
    }

    #[test]
    fn rolling_captures_keep_the_latest_frames_and_polls_see_each_once() {
        let _g = serial();
        let mut cursor = Cursor::default();
        assert_eq!(poll(&mut cursor), Polled::default(), "nothing runs");
        start_rolling(3);
        let mut seen = Vec::new();
        for i in 0..5 {
            {
                let _s = scope("work");
            }
            end_frame();
            if i % 2 == 1 {
                let p = poll(&mut cursor);
                assert_eq!(p.restarted, seen.is_empty());
                seen.extend(p.frames.iter().map(|f| f.index));
            }
        }
        assert!(!is_full(), "a rolling capture never fills");
        assert_eq!(frames_recorded(), 3);
        // Frames 0..=3 were polled; 4 is new.
        let p = poll(&mut cursor);
        assert!(!p.restarted);
        seen.extend(p.frames.iter().map(|f| f.index));
        assert_eq!(seen, [0, 1, 2, 3, 4]);
        assert!(poll(&mut cursor).frames.is_empty());
        // A reader that fell behind gets what is still kept.
        let mut late = Cursor::default();
        let p = poll(&mut late);
        assert!(p.restarted);
        assert_eq!(
            p.frames.iter().map(|f| f.index).collect::<Vec<_>>(),
            [2, 3, 4]
        );
        // A new capture restarts the readers.
        start_rolling(3);
        end_frame();
        let p = poll(&mut cursor);
        assert!(p.restarted);
        assert_eq!(p.frames.len(), 1);
        assert_eq!(p.frames[0].index, 0);
        let capture = stop().unwrap();
        let trace = Capture::from_frames(capture.frames().to_vec()).chrome_trace();
        assert!(
            trace["traceEvents"]
                .as_array()
                .unwrap()
                .iter()
                .any(|e| e["name"] == "frame 0")
        );
    }

    #[test]
    fn nested_spans_and_the_deep_switch() {
        let _g = serial();
        set_deep(true);
        assert!(!is_deep(), "deep needs a running capture");
        start(4);
        assert!(is_deep());
        {
            let _hook = scope("scripts/a.spk::on_update");
            record_nested_span(
                "scripts/a.spk::helper",
                Instant::now(),
                Duration::from_micros(5),
                0,
            );
            record_nested_span(
                "scripts/a.spk::leaf",
                Instant::now(),
                Duration::from_micros(1),
                1,
            );
        }
        end_frame();
        set_deep(false);
        assert!(!is_deep());
        let capture = stop().unwrap();
        let depth = |n: &str| {
            capture.frames()[0]
                .spans
                .iter()
                .find(|s| s.name == n)
                .map(|s| s.depth)
        };
        assert_eq!(depth("scripts/a.spk::on_update"), Some(0));
        assert_eq!(depth("scripts/a.spk::helper"), Some(1));
        assert_eq!(depth("scripts/a.spk::leaf"), Some(2));
        let from = Capture::from_frames(capture.frames().to_vec());
        assert_eq!(from.summary(), capture.summary());
    }

    #[test]
    fn interned_names_are_shared_bounded_and_cut() {
        let a = intern("scripts/x.spk::on_update");
        let b = intern(&String::from("scripts/x.spk::on_update"));
        assert!(std::ptr::eq(a, b));
        let long = "é".repeat(MAX_NAME_LEN);
        let cut = intern(&long);
        assert!(cut.len() <= MAX_NAME_LEN && long.starts_with(cut));
    }
}
