//! The editor's Profiler window model: the latest frames of a capture and
//! what the window shows about them.
//!
//! `ember_core::profiler` records frames process-wide (the editor ends one
//! per tick). [`ProfilerSession`] follows whatever capture runs (one the
//! Profiler window started, or one an agent started with `profiler.start`)
//! by polling the frames that ended since its last look into a ring of the
//! latest [`HISTORY`] frames, so a long recording costs bounded memory and
//! the window can always show the last few seconds.
//!
//! From those frames it derives what the window draws, all plain data so
//! the RPC methods return the same numbers:
//!
//! * [`frame_tree`]: one frame's scopes as a call tree, same-named calls
//!   under the same parent merged, with total and self time;
//! * [`breakdown`]: one frame's time split by category (scripts, physics,
//!   animation, rendering, other simulation) without double counting, for
//!   the stacked timeline;
//! * [`hot_spots`]: scopes ranked by self time over many frames.
//!
//! Recording also writes counters into each frame (entities, physics
//! bodies, process memory) next to the renderer's draw calls.
//!
//! **Targets.** Like Unity's Profiler target, a session records either
//! only the frames in which the game ran ([`ProfileTarget::PlayMode`], the
//! default: press Record, play, stop the game, and the game's frames stay
//! instead of being pushed out by editor frames) or every editor frame
//! ([`ProfileTarget::Editor`], to profile the editor itself). Every frame
//! also carries the editor's own work (`editor: ui`, `editor: paint`,
//! `editor: wait for display`), so its call tree accounts for its time.

use std::collections::{BTreeMap, VecDeque};
use std::path::Path;

use ember_runtime::core::profiler::{self, Capture, Cursor, Frame, Span};
use serde::Serialize;

/// Frames the session keeps (about ten seconds at 60 frames per second).
pub const HISTORY: usize = 600;

/// Which frames a session keeps.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ProfileTarget {
    /// Only the frames in which the game advanced (play mode, not paused):
    /// a recording that runs on after the game stops keeps the game's
    /// frames.
    #[default]
    PlayMode,
    /// Every editor frame, the game's or not (to profile the editor).
    Editor,
}

impl ProfileTarget {
    /// Display name.
    pub fn label(self) -> &'static str {
        match self {
            ProfileTarget::PlayMode => "Play mode",
            ProfileTarget::Editor => "Editor",
        }
    }

    /// Reads `play_mode` / `editor` (RPC).
    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "play_mode" | "play" => Some(ProfileTarget::PlayMode),
            "editor" => Some(ProfileTarget::Editor),
            _ => None,
        }
    }
}

/// Did the game advance in `frame` (its `simulation` scope ran)?
pub fn is_game_frame(frame: &Frame) -> bool {
    frame.spans.iter().any(|s| s.name == GAME_SCOPE)
}

/// The scope every simulated frame opens (`Simulation::frame`).
const GAME_SCOPE: &str = "simulation";

/// The frames of the running (or last) capture, newest last.
#[derive(Debug, Default)]
pub struct ProfilerSession {
    cursor: Cursor,
    frames: VecDeque<Frame>,
    target: ProfileTarget,
    /// Frames of the running capture the target left out.
    skipped: u64,
}

impl ProfilerSession {
    /// Starts a rolling capture that keeps recording until [`Self::stop`]
    /// (replacing one already running), with per-function script timing
    /// when `deep`. The previous frames are forgotten.
    pub fn start(&mut self, deep: bool) {
        self.frames.clear();
        self.skipped = 0;
        profiler::set_deep(deep);
        profiler::start_rolling(HISTORY);
        self.cursor = Cursor::default();
        self.update();
    }

    /// Stops the running capture, keeping its frames for inspection.
    /// `false` when none ran.
    pub fn stop(&mut self) -> bool {
        self.update();
        profiler::set_deep(false);
        profiler::stop().is_some()
    }

    /// Is a capture running?
    pub fn is_recording(&self) -> bool {
        profiler::is_enabled()
    }

    /// Is per-function script timing on?
    pub fn is_deep(&self) -> bool {
        profiler::is_deep()
    }

    /// Switches per-function script timing for the running capture.
    pub fn set_deep(&mut self, deep: bool) {
        profiler::set_deep(deep);
    }

    /// Which frames are kept.
    pub fn target(&self) -> ProfileTarget {
        self.target
    }

    /// Chooses which frames are kept from now on (the kept ones stay).
    pub fn set_target(&mut self, target: ProfileTarget) {
        self.target = target;
    }

    /// Frames of the running capture the target left out (editor frames
    /// while recording play mode).
    pub fn skipped(&self) -> u64 {
        self.skipped
    }

    /// Takes the frames that ended since the last update (the editor calls
    /// this after each tick).
    pub fn update(&mut self) {
        let polled = profiler::poll(&mut self.cursor);
        if polled.restarted {
            self.frames.clear();
            self.skipped = 0;
        }
        for f in polled.frames {
            self.push_frame(f);
        }
    }

    /// Keeps one ended frame if the target wants it.
    fn push_frame(&mut self, f: Frame) {
        if self.target == ProfileTarget::PlayMode && !is_game_frame(&f) {
            self.skipped += 1;
            return;
        }
        if self.frames.len() >= HISTORY {
            self.frames.pop_front();
        }
        self.frames.push_back(f);
    }

    /// Forgets the kept frames (the capture goes on).
    pub fn clear(&mut self) {
        self.frames.clear();
    }

    /// The kept frames, oldest first.
    pub fn frames(&self) -> &VecDeque<Frame> {
        &self.frames
    }

    /// The kept frame numbered `index` (see [`Frame::index`]).
    pub fn frame(&self, index: u64) -> Option<&Frame> {
        let first = self.frames.front()?.index;
        let at = usize::try_from(index.checked_sub(first)?).ok()?;
        self.frames.get(at).filter(|f| f.index == index)
    }

    /// The kept frames as a capture (to summarise or export).
    pub fn capture(&self) -> Capture {
        Capture::from_frames(self.frames.iter().cloned().collect())
    }

    /// Writes the kept frames as a Chrome trace (open it in
    /// <https://ui.perfetto.dev>) to `path`, with the summary table next to
    /// it, like `profiler.stop`.
    ///
    /// # Errors
    /// No frames are kept, or writing failed.
    pub fn export(&self, path: &Path) -> Result<ember_runtime::profiling::ProfileOutput, String> {
        if self.frames.is_empty() {
            return Err("no frames recorded: press Record first".into());
        }
        ember_runtime::profiling::write_capture(&self.capture(), path).map_err(|e| e.to_string())
    }
}

/// Writes this frame's counters (entities, physics bodies, process memory)
/// while a capture runs. Called once per editor tick.
pub fn record_counters(entities: usize, bodies: Option<usize>) {
    if !profiler::is_enabled() {
        return;
    }
    profiler::record_counter("entities", entities as f64);
    if let Some(b) = bodies {
        profiler::record_counter("physics bodies", b as f64);
    }
    if let Some(bytes) = resident_memory() {
        profiler::record_counter("memory (MB)", bytes as f64 / 1_048_576.0);
    }
}

/// The process's resident memory in bytes, where the system says (Linux:
/// `/proc/self/statm`).
pub fn resident_memory() -> Option<u64> {
    if !cfg!(target_os = "linux") {
        return None;
    }
    let text = std::fs::read_to_string("/proc/self/statm").ok()?;
    let pages: u64 = text.split_whitespace().nth(1)?.parse().ok()?;
    Some(pages * 4096)
}

/// One node of a frame's call tree.
#[derive(Clone, Debug, Default, PartialEq, Serialize)]
pub struct TreeNode {
    /// Scope name (`scripts`, `scripts/player.spk::on_update`).
    pub name: String,
    /// Times it ran under this parent in the frame.
    pub calls: u32,
    /// Time including its children, in milliseconds.
    pub total_ms: f64,
    /// Time not spent in a child scope, in milliseconds.
    pub self_ms: f64,
    /// Scopes it opened, costliest first.
    pub children: Vec<TreeNode>,
    /// The entity the rows stand for, in a tree broken down by entity
    /// ([`frame_tree_by_entity`]): a script hook of one entity.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub entity: Option<u64>,
}

/// A span placed in the tree before merging.
struct Raw<'a> {
    span: &'a Span,
    children: Vec<usize>,
}

/// One frame's scopes as a call tree: one root per thread (`Main`,
/// `Thread 1`, ...) when several threads recorded, otherwise the main
/// thread's outermost scopes. Calls of the same name under the same parent
/// are merged (their times and counts add up); children are sorted by total
/// time.
pub fn frame_tree(frame: &Frame) -> Vec<TreeNode> {
    frame_tree_with(frame, false)
}

/// [`frame_tree`] with each script hook split into one row per entity
/// that ran it (what the profiler's "Per entity" switch shows): the
/// entity whose `on_update` costs the most stands out.
pub fn frame_tree_by_entity(frame: &Frame) -> Vec<TreeNode> {
    frame_tree_with(frame, true)
}

fn frame_tree_with(frame: &Frame, by_entity: bool) -> Vec<TreeNode> {
    let mut roots = thread_trees(frame, by_entity);
    if roots.len() == 1 {
        return roots.pop().map(|(_, r)| r).unwrap_or_default();
    }
    roots
        .into_iter()
        .map(|(t, children)| {
            let total_ms = children.iter().map(|c| c.total_ms).sum();
            TreeNode {
                name: if t == 0 {
                    "Main".into()
                } else {
                    format!("Thread {t}")
                },
                calls: 1,
                total_ms,
                self_ms: 0.0,
                children,
                entity: None,
            }
        })
        .collect()
}

/// The call tree of each thread that recorded in `frame`, by thread.
fn thread_trees(frame: &Frame, by_entity: bool) -> Vec<(u32, Vec<TreeNode>)> {
    let mut threads: BTreeMap<u32, Vec<&Span>> = BTreeMap::new();
    for s in &frame.spans {
        threads.entry(s.thread).or_default().push(s);
    }
    threads
        .into_iter()
        .map(|(t, spans)| (t, thread_tree(spans, by_entity)))
        .collect()
}

fn thread_tree(mut spans: Vec<&Span>, by_entity: bool) -> Vec<TreeNode> {
    // Parents start no later than their children and are shallower.
    spans.sort_by(|a, b| {
        a.start_us
            .total_cmp(&b.start_us)
            .then(a.depth.cmp(&b.depth))
    });
    let mut raw: Vec<Raw<'_>> = Vec::with_capacity(spans.len());
    let mut top: Vec<usize> = Vec::new();
    let mut stack: Vec<usize> = Vec::new();
    for s in spans {
        let end = s.start_us + s.dur_us;
        while let Some(&p) = stack.last() {
            let ps = raw[p].span;
            // A parent is shallower and contains the span (with a little
            // slack for clock granularity).
            if ps.depth < s.depth && end <= ps.start_us + ps.dur_us + 0.5 {
                break;
            }
            stack.pop();
        }
        let i = raw.len();
        raw.push(Raw {
            span: s,
            children: Vec::new(),
        });
        match stack.last() {
            Some(&p) => raw[p].children.push(i),
            None => top.push(i),
        }
        stack.push(i);
    }
    merge(&raw, &top, by_entity)
}

fn merge(raw: &[Raw<'_>], ids: &[usize], by_entity: bool) -> Vec<TreeNode> {
    let mut by_name: Vec<((&str, u64), Vec<usize>)> = Vec::new();
    for &i in ids {
        let span = raw[i].span;
        let key = (span.name, if by_entity { span.entity } else { 0 });
        match by_name.iter_mut().find(|(n, _)| *n == key) {
            Some((_, v)) => v.push(i),
            None => by_name.push((key, vec![i])),
        }
    }
    let mut out: Vec<TreeNode> = by_name
        .into_iter()
        .map(|((name, entity), group)| {
            let total_ms: f64 = group.iter().map(|&i| raw[i].span.dur_us / 1000.0).sum();
            let kids: Vec<usize> = group
                .iter()
                .flat_map(|&i| raw[i].children.iter().copied())
                .collect();
            let children = merge(raw, &kids, by_entity);
            let child_ms: f64 = children.iter().map(|c| c.total_ms).sum();
            TreeNode {
                name: name.to_string(),
                calls: u32::try_from(group.len()).unwrap_or(u32::MAX),
                total_ms,
                self_ms: (total_ms - child_ms).max(0.0),
                children,
                entity: (entity != 0).then_some(entity),
            }
        })
        .collect();
    out.sort_by(|a, b| b.total_ms.total_cmp(&a.total_ms));
    out
}

/// The editor scope around acquiring and presenting the window's image
/// (where a vsync'd frame waits for the display).
pub const WAIT_SCOPE: &str = "editor: wait for display";

/// What a scope's time counts as in the timeline.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Category {
    /// Spark hooks and functions.
    Scripts,
    /// Physics sync, step and write-back.
    Physics,
    /// Animation and transform propagation.
    Animation,
    /// Scene extraction, rendering, submission and presentation.
    Render,
    /// The rest of the simulation step.
    Simulation,
    /// The editor's own panels and their painting.
    Editor,
    /// Waiting for the display (vsync) to take the next image.
    Waiting,
}

impl Category {
    /// Every category, in the order the timeline stacks them.
    pub const ALL: [Category; 7] = [
        Category::Scripts,
        Category::Physics,
        Category::Animation,
        Category::Render,
        Category::Simulation,
        Category::Editor,
        Category::Waiting,
    ];

    /// Display name.
    pub fn label(self) -> &'static str {
        match self {
            Category::Scripts => "Scripts",
            Category::Physics => "Physics",
            Category::Animation => "Animation",
            Category::Render => "Rendering",
            Category::Simulation => "Simulation",
            Category::Editor => "Editor UI",
            Category::Waiting => "Waiting (vsync)",
        }
    }

    /// The category a scope name belongs to (`None`: its parent's).
    pub fn of(name: &str) -> Option<Category> {
        if name == WAIT_SCOPE {
            Some(Category::Waiting)
        } else if name.starts_with("editor: ") {
            Some(Category::Editor)
        } else if name == "scripts" || name == "script" || name.contains(".spk::") {
            Some(Category::Scripts)
        } else if name.starts_with("physics") || name == "sim: physics" {
            Some(Category::Physics)
        } else if name.starts_with("animation")
            || name.starts_with("transforms")
            || name == "sim: animation"
        {
            Some(Category::Animation)
        } else if [
            "render", "prepare", "extract", "hud", "submit", "present", "acquire", "wait for",
        ]
        .iter()
        .any(|p| name.starts_with(p))
        {
            Some(Category::Render)
        } else if name == "simulation" || name.starts_with("sim: ") {
            Some(Category::Simulation)
        } else {
            None
        }
    }
}

/// One frame's time by category (milliseconds; each scope's self time
/// counts once, for the nearest categorised scope around it).
#[derive(Clone, Debug, Default, PartialEq, Serialize)]
pub struct Breakdown {
    /// Frame number in its capture.
    pub index: u64,
    /// The whole frame (editor tick to tick).
    pub frame_ms: f64,
    /// Time per category, in [`Category::ALL`] order.
    pub categories: Vec<(Category, f64)>,
    /// Frame time no category claims (between editor frames, uninstrumented).
    pub other_ms: f64,
    /// GPU time the renderer reported in this frame.
    pub gpu_ms: f64,
}

/// One frame's [`Breakdown`].
pub fn breakdown(frame: &Frame) -> Breakdown {
    let mut sums: BTreeMap<Category, f64> = BTreeMap::new();
    fn walk(nodes: &[TreeNode], inherited: Option<Category>, sums: &mut BTreeMap<Category, f64>) {
        for n in nodes {
            let cat = Category::of(&n.name).or(inherited);
            if let Some(c) = cat {
                *sums.entry(c).or_default() += n.self_ms;
            }
            walk(&n.children, cat, sums);
        }
    }
    // Only the main thread's time adds up to the frame.
    let main: Vec<&Span> = frame.spans.iter().filter(|s| s.thread == 0).collect();
    walk(&thread_tree(main, false), None, &mut sums);
    let frame_ms = frame.dur_us / 1000.0;
    let categories: Vec<(Category, f64)> = Category::ALL
        .iter()
        .map(|c| (*c, sums.get(c).copied().unwrap_or(0.0)))
        .collect();
    let claimed: f64 = categories.iter().map(|c| c.1).sum();
    Breakdown {
        index: frame.index,
        frame_ms,
        categories,
        other_ms: (frame_ms - claimed).max(0.0),
        gpu_ms: frame.gpu.iter().map(|g| f64::from(g.1)).sum(),
    }
}

/// One GPU pass group's time (see [`gpu_passes`]).
#[derive(Clone, Debug, Default, PartialEq, Serialize)]
pub struct GpuPassRow {
    /// Pass group (`Shadows`, `Opaque`, `Post`, ...).
    pub name: String,
    /// Its time in the inspected frame, in milliseconds (0 when it did
    /// not run there).
    pub ms: f64,
    /// Average over the frames it ran in.
    pub avg_ms: f64,
    /// Slowest of them.
    pub max_ms: f64,
}

/// The GPU pass groups of `frame` (in the order the GPU ran them), then
/// those only other kept frames ran, each with its average and worst
/// time over `frames`.
pub fn gpu_passes<'a>(
    frame: &Frame,
    frames: impl IntoIterator<Item = &'a Frame>,
) -> Vec<GpuPassRow> {
    let mut rows: Vec<GpuPassRow> = Vec::new();
    let mut counts: Vec<usize> = Vec::new();
    let row = |rows: &mut Vec<GpuPassRow>, name: &str| -> usize {
        match rows.iter().position(|r| r.name == name) {
            Some(i) => i,
            None => {
                rows.push(GpuPassRow {
                    name: name.to_string(),
                    ..GpuPassRow::default()
                });
                rows.len() - 1
            }
        }
    };
    for (name, ms) in &frame.gpu {
        let i = row(&mut rows, name);
        rows[i].ms += f64::from(*ms);
    }
    for f in frames {
        // A pass group timed twice in one frame (two views) adds up.
        let mut sums: Vec<(usize, f64)> = Vec::new();
        for (name, ms) in &f.gpu {
            let i = row(&mut rows, name);
            match sums.iter_mut().find(|s| s.0 == i) {
                Some(s) => s.1 += f64::from(*ms),
                None => sums.push((i, f64::from(*ms))),
            }
        }
        counts.resize(rows.len(), 0);
        for (i, ms) in sums {
            rows[i].avg_ms += ms;
            rows[i].max_ms = rows[i].max_ms.max(ms);
            counts[i] += 1;
        }
    }
    counts.resize(rows.len(), 0);
    for (r, n) in rows.iter_mut().zip(counts) {
        if n > 0 {
            r.avg_ms /= n as f64;
        }
    }
    rows
}

/// A scope ranked by [`hot_spots`].
#[derive(Clone, Debug, Default, PartialEq, Serialize)]
pub struct HotSpot {
    /// Scope name.
    pub name: String,
    /// Average self time per frame, in milliseconds.
    pub self_ms: f64,
    /// Average total time per frame (including what it called).
    pub total_ms: f64,
    /// Average calls per frame.
    pub calls: f64,
    /// Frames in which it ran.
    pub frames: usize,
    /// The entity, for hot spots broken down by entity.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub entity: Option<u64>,
}

/// Scopes ranked by their self time over `frames` (averaged per frame
/// over all of them), costliest first, at most `limit`. A recursive scope
/// counts its nested runs' totals again in `total_ms`.
pub fn hot_spots<'a>(frames: impl IntoIterator<Item = &'a Frame>, limit: usize) -> Vec<HotSpot> {
    hot_spots_with(frames, limit, false)
}

/// [`hot_spots`] with script hooks ranked per entity (one row per entity
/// and hook).
pub fn hot_spots_by_entity<'a>(
    frames: impl IntoIterator<Item = &'a Frame>,
    limit: usize,
) -> Vec<HotSpot> {
    hot_spots_with(frames, limit, true)
}

fn hot_spots_with<'a>(
    frames: impl IntoIterator<Item = &'a Frame>,
    limit: usize,
    by_entity: bool,
) -> Vec<HotSpot> {
    #[derive(Default)]
    struct Acc {
        self_ms: f64,
        total_ms: f64,
        calls: u64,
        frames: usize,
        last: Option<u64>,
    }
    fn walk(nodes: &[TreeNode], index: u64, acc: &mut BTreeMap<(String, Option<u64>), Acc>) {
        for n in nodes {
            let a = acc.entry((n.name.clone(), n.entity)).or_default();
            a.self_ms += n.self_ms;
            a.total_ms += n.total_ms;
            a.calls += u64::from(n.calls);
            if a.last != Some(index) {
                a.last = Some(index);
                a.frames += 1;
            }
            walk(&n.children, index, acc);
        }
    }
    let mut acc: BTreeMap<(String, Option<u64>), Acc> = BTreeMap::new();
    let mut count = 0usize;
    for f in frames {
        count += 1;
        for (_, tree) in thread_trees(f, by_entity) {
            walk(&tree, f.index, &mut acc);
        }
    }
    if count == 0 {
        return Vec::new();
    }
    let n = count as f64;
    let mut out: Vec<HotSpot> = acc
        .into_iter()
        .map(|((name, entity), a)| HotSpot {
            name,
            entity,
            self_ms: a.self_ms / n,
            total_ms: a.total_ms / n,
            calls: a.calls as f64 / n,
            frames: a.frames,
        })
        .collect();
    out.sort_by(|a, b| b.self_ms.total_cmp(&a.self_ms).then(a.name.cmp(&b.name)));
    out.truncate(limit);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn span(name: &'static str, start: f64, dur: f64, depth: u16) -> Span {
        Span {
            name,
            start_us: start,
            dur_us: dur,
            depth,
            thread: 0,
            entity: 0,
        }
    }

    /// A frame of 10 ms: simulation (4 ms) with scripts (3 ms: two calls
    /// of one hook, 1 ms each, one with a helper of 0.5 ms) and physics
    /// (0.5 ms); render (2 ms) with extract (1 ms).
    fn sample(index: u64) -> Frame {
        Frame {
            index,
            start_us: 0.0,
            dur_us: 10_000.0,
            spans: vec![
                span("scripts/a.spk::helper", 1_100.0, 500.0, 3),
                span("scripts/a.spk::on_update", 1_000.0, 1_000.0, 2),
                span("scripts/a.spk::on_update", 2_000.0, 1_000.0, 2),
                span("scripts", 900.0, 3_000.0, 1),
                span("physics: step", 3_950.0, 500.0, 1),
                span("simulation", 500.0, 4_000.0, 0),
                span("extract: draws", 5_000.0, 1_000.0, 1),
                span("render", 5_000.0, 2_000.0, 0),
            ],
            gpu: vec![("Opaque", 1.5), ("Post", 0.5)],
            counters: vec![("draw calls", 12.0)],
        }
    }

    fn approx(a: f64, b: f64) -> bool {
        (a - b).abs() < 1e-9
    }

    #[test]
    fn trees_nest_merge_and_split_self_time() {
        let tree = frame_tree(&sample(0));
        let names: Vec<&str> = tree.iter().map(|n| n.name.as_str()).collect();
        assert_eq!(names, ["simulation", "render"], "costliest first");
        let sim = &tree[0];
        assert!(approx(sim.total_ms, 4.0));
        assert!(approx(sim.self_ms, 0.5), "{}", sim.self_ms);
        let scripts = &sim.children[0];
        assert_eq!(scripts.name, "scripts");
        let hook = &scripts.children[0];
        assert_eq!(hook.name, "scripts/a.spk::on_update");
        assert_eq!(hook.calls, 2);
        assert!(approx(hook.total_ms, 2.0));
        assert!(approx(hook.self_ms, 1.5));
        assert_eq!(hook.children[0].name, "scripts/a.spk::helper");
        assert!(approx(scripts.self_ms, 1.0));
        assert_eq!(sim.children[1].name, "physics: step");
    }

    #[test]
    fn breakdown_counts_each_scope_once() {
        let b = breakdown(&sample(3));
        assert_eq!(b.index, 3);
        let get = |c: Category| b.categories.iter().find(|x| x.0 == c).unwrap().1;
        assert!(approx(get(Category::Scripts), 3.0));
        assert!(approx(get(Category::Physics), 0.5));
        assert!(approx(get(Category::Render), 2.0));
        assert!(approx(get(Category::Simulation), 0.5));
        assert!(approx(get(Category::Animation), 0.0));
        assert!(approx(b.other_ms, 4.0));
        assert!(approx(b.gpu_ms, 2.0));
        assert_eq!(Category::of("scripts/x.spk::f"), Some(Category::Scripts));
        assert_eq!(Category::of("acquire"), Some(Category::Render));
        assert_eq!(
            Category::of("prepare: collect draws"),
            Some(Category::Render)
        );
        assert_eq!(Category::of("frame"), None);
    }

    #[test]
    fn hot_spots_rank_self_time_per_frame() {
        let frames = [sample(0), sample(1)];
        let spots = hot_spots(&frames, 3);
        assert_eq!(spots.len(), 3);
        assert_eq!(spots[0].name, "scripts/a.spk::on_update");
        assert!(approx(spots[0].self_ms, 1.5));
        assert!(approx(spots[0].calls, 2.0));
        assert_eq!(spots[0].frames, 2);
        assert!(spots.windows(2).all(|w| w[0].self_ms >= w[1].self_ms));
        assert!(hot_spots(std::iter::empty(), 5).is_empty());
    }

    #[test]
    fn hooks_break_down_by_entity_on_request() {
        let mut f = Frame::default();
        let hook = "scripts/e.spk::on_update";
        for (start, dur, entity) in [(0.0, 100.0, 7), (200.0, 300.0, 9), (600.0, 100.0, 7)] {
            f.spans.push(Span {
                entity,
                ..span(hook, start, dur, 0)
            });
        }
        f.spans.push(span("helper", 210.0, 50.0, 1));
        let merged = frame_tree(&f);
        assert_eq!(merged.len(), 1);
        assert_eq!((merged[0].calls, merged[0].entity), (3, None));
        let split = frame_tree_by_entity(&f);
        let rows: Vec<(Option<u64>, u32, f64)> = split
            .iter()
            .map(|n| (n.entity, n.calls, n.total_ms))
            .collect();
        assert_eq!(rows, [(Some(9), 1, 0.3), (Some(7), 2, 0.2)]);
        assert_eq!(
            split[0].children[0].name, "helper",
            "children stay under their entity"
        );
        let spots = hot_spots_by_entity([&f], 10);
        assert_eq!(spots[0].entity, Some(9));
        assert!(hot_spots([&f], 10).iter().all(|s| s.entity.is_none()));
    }

    #[test]
    fn threads_get_their_own_roots() {
        let mut f = sample(0);
        f.spans.push(Span {
            name: "worker job",
            start_us: 100.0,
            dur_us: 300.0,
            depth: 0,
            thread: 1,
            entity: 0,
        });
        let tree = frame_tree(&f);
        let names: Vec<&str> = tree.iter().map(|n| n.name.as_str()).collect();
        assert_eq!(names, ["Main", "Thread 1"]);
        assert_eq!(tree[1].children[0].name, "worker job");
        // Worker time does not count towards the main thread's frame.
        assert!(approx(breakdown(&f).other_ms, 4.0));
        let spots = hot_spots([&f], 50);
        assert!(
            spots
                .iter()
                .all(|s| s.name != "Main" && s.name != "Thread 1")
        );
        assert!(spots.iter().any(|s| s.name == "worker job"));
    }

    #[test]
    fn editor_scopes_have_their_own_categories() {
        assert_eq!(Category::of("editor: ui"), Some(Category::Editor));
        assert_eq!(Category::of("editor: paint"), Some(Category::Editor));
        assert_eq!(Category::of(WAIT_SCOPE), Some(Category::Waiting));
        let mut f = sample(0);
        f.spans.push(span("editor: ui", 7_000.0, 1_000.0, 0));
        f.spans.push(span(WAIT_SCOPE, 8_000.0, 1_500.0, 0));
        let b = breakdown(&f);
        let get = |c: Category| b.categories.iter().find(|x| x.0 == c).unwrap().1;
        assert!(approx(get(Category::Editor), 1.0));
        assert!(approx(get(Category::Waiting), 1.5));
        assert!(approx(b.other_ms, 1.5));
    }

    #[test]
    fn play_mode_target_keeps_only_game_frames() {
        let game = sample(0);
        let mut editor = sample(1);
        editor
            .spans
            .retain(|s| s.name == "render" || s.name == "extract: draws");
        assert!(is_game_frame(&game));
        assert!(!is_game_frame(&editor));
        assert_eq!(ProfileTarget::default(), ProfileTarget::PlayMode);
        assert_eq!(ProfileTarget::parse("editor"), Some(ProfileTarget::Editor));
        assert_eq!(ProfileTarget::parse("nope"), None);
        // A recording that runs on after the game stopped keeps its frames.
        let mut session = ProfilerSession::default();
        session.push_frame(game.clone());
        for _ in 0..HISTORY + 5 {
            session.push_frame(editor.clone());
        }
        assert_eq!(session.frames().len(), 1);
        assert_eq!(session.skipped(), HISTORY as u64 + 5);
        session.set_target(ProfileTarget::Editor);
        session.push_frame(editor.clone());
        assert_eq!(session.frames().len(), 2);
    }

    #[test]
    fn gpu_passes_list_the_frame_then_averages() {
        let a = sample(0);
        let mut b = sample(1);
        b.gpu = vec![("Opaque", 2.5), ("Shadows", 1.0)];
        let rows = gpu_passes(&a, [&a, &b]);
        let names: Vec<&str> = rows.iter().map(|r| r.name.as_str()).collect();
        assert_eq!(names, ["Opaque", "Post", "Shadows"]);
        assert!(approx(rows[0].ms, 1.5));
        assert!(approx(rows[0].avg_ms, 2.0));
        assert!(approx(rows[0].max_ms, 2.5));
        assert!(approx(rows[2].ms, 0.0), "not in the inspected frame");
        assert!(approx(rows[2].avg_ms, 1.0));
    }

    #[test]
    fn memory_is_measured_on_linux() {
        if cfg!(target_os = "linux") {
            assert!(resident_memory().unwrap() > 1_000_000);
        }
    }
}
