//! Frame statistics: draw calls, triangles and GPU time per pass group.
//!
//! Technical artists judge a scene by what it costs, not only by how it
//! looks, so the renderer reports what its last frame drew and, where the
//! GPU supports timestamp queries, how long each group of passes took on
//! the GPU.
//!
//! Counting happens in the draw helpers through atomics (the pass encoders
//! only borrow the renderer immutably) and is always on: it costs two
//! atomic adds per draw. GPU timing is off until asked for
//! ([`GpuTiming`], `Renderer::set_gpu_timing` / `request_gpu_timing`), so a
//! shipped game never pays for queries, readbacks and polls nobody reads.
//! While on, it writes a timestamp between pass groups into one query set,
//! resolves it at the end of the frame and copies it into one of a few
//! readback buffers; the buffer is mapped after the frame is submitted and
//! read a frame or two later without ever waiting for the GPU.
//!
//! Inside the groups, the passes that usually dominate get their own
//! timings ([`FrameStats::gpu_details`], [`GPU_DETAILS`]): each shadow
//! cascade and the local-light shadow atlas (separate passes, measured on
//! every device that measures the groups), and the draw groups of the
//! forward pass (opaque, outlines, sky and fog, transparent), which share
//! one render pass and so are measured only where the device writes
//! timestamps inside passes (`TIMESTAMP_QUERY_INSIDE_PASSES`, not at
//! pass boundaries). Detail timestamps go into the same query set after the
//! group marks; a frame only resolves the ones it wrote.
//!
//! Per-draw timings ([`FrameStats::gpu_draws`]) are a separate opt-in
//! (`Renderer::set_draw_timing` / `request_draw_timing`) on top of that,
//! because a timestamp pair around every forward draw perturbs what it
//! measures more than the group marks do. Each opaque and transparent
//! forward draw (one instanced batch: a mesh with one material) is
//! bracketed inside the forward pass, up to [`MAX_TIMED_DRAWS`] per frame
//! (wgpu caps a query set at 4096 queries), on devices that write
//! timestamps inside passes only. A draw's time is when its work finished
//! minus when the GPU reached it: the GPU overlaps consecutive draws, so a
//! small draw behind a large one can read near zero, and the times need not
//! add up to the group's. They rank draws by cost; they are not exact
//! costs. With timing off, the draw loops pay one `Option` check per batch.
//!
//! Timestamps go straight into the command encoder where the device has
//! `TIMESTAMP_QUERY_INSIDE_ENCODERS`. Devices with only `TIMESTAMP_QUERY`
//! (Apple's Metal among them) sample at pass boundaries, so there every
//! pass of the frame records when it begins and ends (its
//! `timestamp_writes`, see `GpuTimer::render_pass_writes`), and a group
//! ends when the last of its passes, and every pass before them, ended. A
//! group's time is the time from the previous group's end to its own; the
//! first group starts when the frame's first pass begins, and a pass of
//! another group still running counts until it ends, as with the encoder's
//! marks. Separate marker passes (an empty compute pass sampling where it
//! begins) measured nothing on an Apple M1: Metal does not sample an
//! encoder without work (every group read 0 ms), and with a dispatch the
//! marker, depending on no earlier pass, ran alongside them (a frame of
//! 4 million triangles read 0.4 ms). Shadow cascades and the local-light
//! atlas are passes of their own, so they keep their timings there; draw
//! groups and draws inside the forward pass are not timed. Without
//! `TIMESTAMP_QUERY` (or while every readback buffer is still in flight)
//! the frame is not timed and timings are reported as unavailable.

use std::sync::Arc;
use std::sync::atomic::{AtomicU8, AtomicU32, AtomicU64, Ordering};

use crate::context::GpuContext;

/// The pass groups GPU time is reported for, in frame order. A pass added
/// to the frame counts towards the group it is encoded in.
pub const GPU_PASS_GROUPS: [&str; 7] = [
    "Shadows",
    "Depth prepass",
    "Ambient occlusion & GI",
    "Opaque & transparent",
    "Particles",
    "Post (exposure, bloom, DoF)",
    "Tone map & output",
];

/// Timestamps per frame: one before the first group and one after each.
const MARKS: u32 = GPU_PASS_GROUPS.len() as u32 + 1;

/// The passes timed inside the groups (see the module docs): (name, the
/// group of [`GPU_PASS_GROUPS`] it belongs to). A frame reports the ones it
/// drew.
pub const GPU_DETAILS: [(&str, usize); 9] = [
    ("Shadow cascade 1", 0),
    ("Shadow cascade 2", 0),
    ("Shadow cascade 3", 0),
    ("Shadow cascade 4", 0),
    ("Local light shadows", 0),
    ("Opaque draws", 3),
    ("Outline draws", 3),
    ("Sky & fog", 3),
    ("Transparent draws", 3),
];

/// Index into [`GPU_DETAILS`] of the first shadow cascade.
pub(crate) const DETAIL_CASCADE: usize = 0;
/// Index into [`GPU_DETAILS`] of the local-light shadow atlas.
pub(crate) const DETAIL_LOCAL_SHADOWS: usize = 4;
/// Index into [`GPU_DETAILS`] of the forward pass's opaque draws (outlines,
/// sky & fog and transparent draws follow).
pub(crate) const DETAIL_OPAQUE: usize = 5;

/// Timestamps for details: a start and an end for each.
const DETAIL_QUERIES: u32 = 2 * GPU_DETAILS.len() as u32;

/// The most passes a frame times where timestamps are taken at pass
/// boundaries (a frame has a few dozen); later passes count towards the
/// group of the next timed one.
pub(crate) const MAX_TIMED_PASSES: u32 = 256;

/// The most forward draws a frame times ([`FrameStats::gpu_draws`]); later
/// draws are not timed.
pub const MAX_TIMED_DRAWS: u32 = 1024;

// One query set holds the group marks, the details and every timed draw.
const _: () = assert!(MARKS + DETAIL_QUERIES + 2 * MAX_TIMED_DRAWS <= wgpu::QUERY_SET_MAX_QUERIES);
const _: () = assert!(2 * MAX_TIMED_PASSES <= wgpu::QUERY_SET_MAX_QUERIES);

/// Readback buffers in flight (a frame's timings are read up to this many
/// frames later).
const SLOTS: usize = 3;

/// The GPU time of one pass group.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct PassTiming {
    /// Group name (one of [`GPU_PASS_GROUPS`]).
    pub name: &'static str,
    /// Milliseconds on the GPU.
    pub ms: f32,
}

/// The GPU time of one forward draw (see the module docs for what it
/// measures).
#[derive(Clone, Debug, PartialEq)]
pub struct DrawTiming {
    /// The mesh drawn.
    pub mesh: crate::frame::MeshHandle,
    /// A name for the mesh. The renderer leaves it empty; hosts that know
    /// their meshes' names fill it in (`SceneRenderer::frame_stats`).
    pub label: String,
    /// Instances drawn by the one draw call.
    pub instances: u32,
    /// Triangles drawn (instances included).
    pub triangles: u64,
    /// Drawn with the transparent draws (blended, back to front).
    pub transparent: bool,
    /// Milliseconds on the GPU.
    pub ms: f32,
}

/// What a timed draw drew, recorded while the pass is encoded.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct DrawInfo {
    pub mesh: crate::frame::MeshHandle,
    pub instances: u32,
    pub triangles: u64,
    pub transparent: bool,
}

/// A CPU phase of the last rendered frame, measured with the wall clock
/// (always on: a few clock reads per frame). The runtime forwards these to
/// its frame profiler, which this crate cannot depend on.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct CpuTiming {
    /// Phase name: `renderer: prepare` (culling, batching, uploads),
    /// `renderer: encode` (recording passes) or `renderer: submit`.
    pub name: &'static str,
    /// When the phase began.
    pub start: std::time::Instant,
    /// How long it took.
    pub duration: std::time::Duration,
}

/// One local-light shadow tile of a frame (see `docs/renderer.md`, *Lights and shadows*).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ShadowTileStats {
    /// Edge length in texels (lights covering less of the screen get smaller tiles).
    pub size: u32,
    /// Whether its depth was rendered this frame (`false`: reused from an earlier frame).
    pub rendered: bool,
}

/// Shadow passes a renderer rendered since it was created
/// ([`super::Renderer::shadow_render_counts`]).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ShadowRenderCounts {
    /// Sun cascades rendered (each one layer of the cascaded shadow map).
    pub cascades: u64,
    /// Local-light atlas tiles rendered (a spot light's tile, a point light's cube face).
    pub tiles: u64,
}

/// What the last rendered frame cost.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct FrameStats {
    /// Mesh draw calls (shadow maps, depth prepass, forward and outline
    /// passes; full-screen passes are not counted).
    pub draw_calls: u32,
    /// Triangles submitted by those draws (instances included).
    pub triangles: u64,
    /// Those draw calls that read the slim vertex stream (`SlimVertex`): depth prepass and
    /// shadow draws of opaque rigid meshes.
    pub slim_draw_calls: u32,
    /// Triangles left out of the depth prepass and the opaque forward pass because they
    /// face away from the camera (see `Renderer::set_facing_culling`); not in `triangles`.
    pub facing_culled_triangles: u64,
    /// GPU time per pass group of a recent frame, or `None` when the device
    /// cannot measure it (or no measurement has arrived yet).
    pub gpu_passes: Option<Vec<PassTiming>>,
    /// GPU time of the passes inside the groups that frame drew, in frame
    /// order ([`GPU_DETAILS`]: each shadow cascade, the local-light shadow
    /// atlas and, where the device times inside passes, the forward pass's
    /// draw groups); `None` with `gpu_passes`.
    pub gpu_details: Option<Vec<PassTiming>>,
    /// GPU time of each forward draw of that frame, costliest first, while
    /// draw timing is on and the device writes timestamps inside passes
    /// (`None` otherwise). At most [`MAX_TIMED_DRAWS`].
    pub gpu_draws: Option<Vec<DrawTiming>>,
    /// CPU time of the renderer's phases in the last frame.
    pub cpu: Vec<CpuTiming>,
    /// The local-light shadow tiles of the last frame, light by light.
    pub local_shadow_tiles: Vec<ShadowTileStats>,
    /// Sun shadow cascades rendered by the last frame (the others kept their depth: their
    /// projection and casters did not change).
    pub shadow_cascades_rendered: u32,
}

impl FrameStats {
    /// Total GPU time of the measured passes, in milliseconds.
    pub fn gpu_total_ms(&self) -> Option<f32> {
        self.gpu_passes
            .as_ref()
            .map(|p| p.iter().map(|t| t.ms).sum())
    }
}

/// Draw call and triangle counters, written by the draw helpers.
#[derive(Debug, Default)]
pub(crate) struct DrawCounter {
    draws: AtomicU32,
    triangles: AtomicU64,
    slim: AtomicU32,
    facing_culled: AtomicU64,
}

impl DrawCounter {
    /// Starts a new frame.
    pub(crate) fn reset(&self) {
        self.draws.store(0, Ordering::Relaxed);
        self.triangles.store(0, Ordering::Relaxed);
        self.slim.store(0, Ordering::Relaxed);
        self.facing_culled.store(0, Ordering::Relaxed);
    }

    /// Counts triangles a draw left out because they face away from the camera.
    pub(crate) fn add_facing_culled(&self, triangles: u64) {
        self.facing_culled.fetch_add(triangles, Ordering::Relaxed);
    }

    /// Counts one of the draws as reading the slim vertex stream.
    pub(crate) fn add_slim(&self) {
        self.slim.fetch_add(1, Ordering::Relaxed);
    }

    /// Counts one draw of `instances` instances of `index_count` indices.
    pub(crate) fn add(&self, index_count: u32, instances: u32) {
        self.draws.fetch_add(1, Ordering::Relaxed);
        self.triangles.fetch_add(
            u64::from(index_count / 3) * u64::from(instances),
            Ordering::Relaxed,
        );
    }

    /// The counts so far: draws, triangles, slim draws, triangles left out by facing.
    pub(crate) fn get(&self) -> (u32, u64, u32, u64) {
        (
            self.draws.load(Ordering::Relaxed),
            self.triangles.load(Ordering::Relaxed),
            self.slim.load(Ordering::Relaxed),
            self.facing_culled.load(Ordering::Relaxed),
        )
    }
}

const FREE: u8 = 0;
const ENCODED: u8 = 1;
const MAPPING: u8 = 2;
const READY: u8 = 3;
const FAILED: u8 = 4;

#[derive(Debug)]
struct Slot {
    buffer: wgpu::Buffer,
    state: Arc<AtomicU8>,
    /// The details the frame in this buffer measured: (detail, its start
    /// query index).
    details: Vec<(usize, u32)>,
    /// The draws it timed: (what was drawn, its start query index).
    draws: Vec<(DrawInfo, u32)>,
    /// Timestamps at pass boundaries: what the frame recorded.
    passes: PassLog,
    /// How many queries the frame resolved.
    queries: u32,
}

/// The passes of a frame timed at their boundaries (devices without
/// timestamps inside encoders). Pass `i` wrote its beginning to query `2i`
/// and its end to query `2i + 1`.
#[derive(Clone, Debug, Default)]
struct PassLog {
    /// Passes timed.
    count: u32,
    /// Passes timed when each group of [`GPU_PASS_GROUPS`] ended.
    group_ends: [u32; GPU_PASS_GROUPS.len()],
    /// The details: (detail, first pass, end of its passes), in frame order.
    details: Vec<(usize, u32, u32)>,
}

/// The details a frame being encoded measured (written while the passes
/// are recorded through a shared reference, read when the frame ends).
#[derive(Debug, Default)]
struct DetailLog {
    /// (detail, start query index), in frame order.
    spans: Vec<(usize, u32)>,
    /// (draw, start query index), in frame order.
    draws: Vec<(DrawInfo, u32)>,
    /// Draws started this frame (at most [`MAX_TIMED_DRAWS`], so the draws
    /// never take the details' queries).
    timed: u32,
    /// The next free query index.
    next: u32,
    /// The passes timed at their boundaries.
    passes: PassLog,
}

/// Whether the renderer measures GPU time per pass group.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum GpuTiming {
    /// No timestamp queries (the default; what a shipped game uses).
    #[default]
    Off,
    /// Timestamps the best way the device supports: inside the command
    /// encoder, or at the boundaries of every pass where the device only
    /// samples there.
    On,
    /// Always at pass boundaries (what devices without
    /// `TIMESTAMP_QUERY_INSIDE_ENCODERS` use; selectable so that path is
    /// tested on every machine).
    PassBoundaries,
}

/// GPU timestamp queries between pass groups (see the module docs).
#[derive(Debug)]
pub(crate) struct GpuTimer {
    queries: wgpu::QuerySet,
    resolve: wgpu::Buffer,
    slots: Vec<Slot>,
    /// Nanoseconds per timestamp tick.
    period_ns: f32,
    /// Whether timestamps are written at pass boundaries (the passes'
    /// `timestamp_writes`) rather than into the encoder.
    at_passes: bool,
    /// The latest timestamp of the newest measurement taken at pass
    /// boundaries: samples older than it are left over from an earlier
    /// frame (a pass the device did not sample keeps its query's old value).
    floor: u64,
    /// Whether timestamps can be written inside render passes.
    inside_passes: bool,
    /// The slot the frame being encoded writes into.
    current: Option<usize>,
    /// Whether forward draws are timed (draw timing asked for and the
    /// device writes timestamps inside passes).
    draws: bool,
    /// Whether draw timing was asked for (whatever the device can do).
    draws_wanted: bool,
    /// Queries in the set.
    count: u32,
    /// The details of the frame being encoded.
    details: std::sync::Mutex<DetailLog>,
    latest: Option<Measurement>,
}

/// One frame's readings.
#[derive(Clone, Debug, Default)]
pub(crate) struct Measurement {
    /// Pass groups.
    pub groups: Vec<PassTiming>,
    /// Details inside the groups.
    pub details: Vec<PassTiming>,
    /// Forward draws, costliest first (`None` when draws are not timed).
    pub draws: Option<Vec<DrawTiming>>,
}

/// A forward draw being timed ([`GpuTimer::draw_start`]).
#[derive(Debug, Clone, Copy)]
pub(crate) struct DrawMark {
    info: DrawInfo,
    start: u32,
}

/// A detail being measured: started by [`GpuTimer::detail_start`] (or
/// [`GpuTimer::pass_detail_start`]), ended by the matching `…_end`.
#[derive(Debug, Clone, Copy)]
pub(crate) struct DetailMark {
    detail: usize,
    start: u32,
}

impl GpuTimer {
    /// The features timing uses when the adapter has them
    /// (`TIMESTAMP_QUERY` is required, writing inside encoders optional).
    pub(crate) const FEATURES: wgpu::Features = wgpu::Features::TIMESTAMP_QUERY
        .union(wgpu::Features::TIMESTAMP_QUERY_INSIDE_ENCODERS)
        .union(wgpu::Features::TIMESTAMP_QUERY_INSIDE_PASSES);

    /// A timer in `mode` (timing forward draws too with `draws`), or `None`
    /// when timing is off or the device cannot write timestamps at all.
    pub(crate) fn new(ctx: &GpuContext, mode: GpuTiming, draws: bool) -> Option<Self> {
        let features = ctx.device.features();
        if mode == GpuTiming::Off || !features.contains(wgpu::Features::TIMESTAMP_QUERY) {
            return None;
        }
        let at_passes = mode == GpuTiming::PassBoundaries
            || !features.contains(wgpu::Features::TIMESTAMP_QUERY_INSIDE_ENCODERS);
        let inside_passes =
            !at_passes && features.contains(wgpu::Features::TIMESTAMP_QUERY_INSIDE_PASSES);
        let timed_draws = draws && inside_passes;
        let count = if at_passes {
            2 * MAX_TIMED_PASSES
        } else {
            MARKS + DETAIL_QUERIES + if timed_draws { 2 * MAX_TIMED_DRAWS } else { 0 }
        };
        let size = u64::from(count) * u64::from(wgpu::QUERY_SIZE);
        let queries = ctx.device.create_query_set(&wgpu::QuerySetDescriptor {
            label: Some("ember gpu timing"),
            ty: wgpu::QueryType::Timestamp,
            count,
        });
        let resolve = ctx.device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("ember gpu timing resolve"),
            size,
            usage: wgpu::BufferUsages::QUERY_RESOLVE | wgpu::BufferUsages::COPY_SRC,
            mapped_at_creation: false,
        });
        let slots = (0..SLOTS)
            .map(|_| Slot {
                buffer: ctx.device.create_buffer(&wgpu::BufferDescriptor {
                    label: Some("ember gpu timing readback"),
                    size,
                    usage: wgpu::BufferUsages::MAP_READ | wgpu::BufferUsages::COPY_DST,
                    mapped_at_creation: false,
                }),
                state: Arc::new(AtomicU8::new(FREE)),
                details: Vec::new(),
                draws: Vec::new(),
                passes: PassLog::default(),
                queries: 0,
            })
            .collect();
        Some(Self {
            queries,
            resolve,
            slots,
            period_ns: ctx.queue.get_timestamp_period(),
            at_passes,
            floor: 0,
            inside_passes,
            draws: timed_draws,
            draws_wanted: draws,
            count,
            current: None,
            details: std::sync::Mutex::new(DetailLog::default()),
            latest: None,
        })
    }

    /// Reserves two queries for a detail (`None` when the frame is not
    /// timed or the queries ran out).
    fn reserve(&self, detail: usize) -> Option<DetailMark> {
        if self.current.is_none() || detail >= GPU_DETAILS.len() {
            return None;
        }
        let mut log = self.details.lock().ok()?;
        let start = log.next;
        if start + 2 > self.count {
            return None;
        }
        log.next += 2;
        Some(DetailMark { detail, start })
    }

    /// Records a finished detail.
    fn finish(&self, mark: DetailMark) {
        if let Ok(mut log) = self.details.lock() {
            log.spans.push((mark.detail, mark.start));
        }
    }

    /// Starts timing detail `detail` (an index into [`GPU_DETAILS`])
    /// between passes of the encoder.
    pub(crate) fn detail_start(
        &self,
        encoder: &mut wgpu::CommandEncoder,
        detail: usize,
    ) -> Option<DetailMark> {
        if self.at_passes {
            // The detail spans the passes timed until its end.
            if self.current.is_none() || detail >= GPU_DETAILS.len() {
                return None;
            }
            let log = self.details.lock().ok()?;
            return Some(DetailMark {
                detail,
                start: log.passes.count,
            });
        }
        let mark = self.reserve(detail)?;
        self.write(encoder, mark.start);
        Some(mark)
    }

    /// Ends a detail started with [`Self::detail_start`].
    pub(crate) fn detail_end(&self, encoder: &mut wgpu::CommandEncoder, mark: Option<DetailMark>) {
        let Some(mark) = mark else {
            return;
        };
        if self.at_passes {
            if let Ok(mut log) = self.details.lock() {
                let end = log.passes.count;
                log.passes.details.push((mark.detail, mark.start, end));
            }
            return;
        }
        self.write(encoder, mark.start + 1);
        self.finish(mark);
    }

    /// Reserves the beginning and end queries of the next pass, when
    /// timestamps are taken at pass boundaries and this frame is timed.
    fn reserve_pass(&self) -> Option<u32> {
        if !self.at_passes || self.current.is_none() {
            return None;
        }
        let mut log = self.details.lock().ok()?;
        if log.passes.count >= MAX_TIMED_PASSES {
            return None;
        }
        let start = 2 * log.passes.count;
        log.passes.count += 1;
        log.next = start + 2;
        Some(start)
    }

    /// The `timestamp_writes` of a render pass of the frame: where the
    /// device samples only at pass boundaries, every pass records when it
    /// begins and ends (see the module docs); `None` elsewhere.
    pub(crate) fn render_pass_writes(&self) -> Option<wgpu::RenderPassTimestampWrites<'_>> {
        let start = self.reserve_pass()?;
        Some(wgpu::RenderPassTimestampWrites {
            query_set: &self.queries,
            beginning_of_pass_write_index: Some(start),
            end_of_pass_write_index: Some(start + 1),
        })
    }

    /// [`Self::render_pass_writes`] for a compute pass.
    pub(crate) fn compute_pass_writes(&self) -> Option<wgpu::ComputePassTimestampWrites<'_>> {
        let start = self.reserve_pass()?;
        Some(wgpu::ComputePassTimestampWrites {
            query_set: &self.queries,
            beginning_of_pass_write_index: Some(start),
            end_of_pass_write_index: Some(start + 1),
        })
    }

    /// Starts timing detail `detail` inside a render pass (only where the
    /// device writes timestamps inside passes).
    pub(crate) fn pass_detail_start(
        &self,
        pass: &mut wgpu::RenderPass<'_>,
        detail: usize,
    ) -> Option<DetailMark> {
        if !self.inside_passes {
            return None;
        }
        let mark = self.reserve(detail)?;
        pass.write_timestamp(&self.queries, mark.start);
        Some(mark)
    }

    /// Ends a detail started with [`Self::pass_detail_start`].
    pub(crate) fn pass_detail_end(
        &self,
        pass: &mut wgpu::RenderPass<'_>,
        mark: Option<DetailMark>,
    ) {
        if let Some(mark) = mark {
            pass.write_timestamp(&self.queries, mark.start + 1);
            self.finish(mark);
        }
    }

    /// Starts timing a forward draw inside its pass (`None` when draws are
    /// not timed, the frame is not timed or [`MAX_TIMED_DRAWS`] were).
    pub(crate) fn draw_start(
        &self,
        pass: &mut wgpu::RenderPass<'_>,
        info: DrawInfo,
    ) -> Option<DrawMark> {
        if !self.draws || self.current.is_none() {
            return None;
        }
        let start = {
            let mut log = self.details.lock().ok()?;
            let start = log.next;
            if log.timed >= MAX_TIMED_DRAWS || start + 2 > self.count {
                return None;
            }
            log.timed += 1;
            log.next += 2;
            start
        };
        pass.write_timestamp(&self.queries, start);
        Some(DrawMark { info, start })
    }

    /// Ends a draw started with [`Self::draw_start`].
    pub(crate) fn draw_end(&self, pass: &mut wgpu::RenderPass<'_>, mark: Option<DrawMark>) {
        if let Some(mark) = mark {
            pass.write_timestamp(&self.queries, mark.start + 1);
            if let Ok(mut log) = self.details.lock() {
                log.draws.push((mark.info, mark.start));
            }
        }
    }

    /// Whether forward draws are timed.
    pub(crate) fn times_draws(&self) -> bool {
        self.draws && self.current.is_some()
    }

    /// Whether draw timing was asked for when this timer was made.
    pub(crate) fn draws_wanted(&self) -> bool {
        self.draws_wanted
    }

    /// Whether this timer takes timestamps at pass boundaries.
    pub(crate) fn times_at_passes(&self) -> bool {
        self.at_passes
    }

    /// Writes timestamp `index` at this point of the encoder (never at pass
    /// boundaries: there the passes write them).
    fn write(&self, encoder: &mut wgpu::CommandEncoder, index: u32) {
        if !self.at_passes {
            encoder.write_timestamp(&self.queries, index);
        }
    }

    /// Starts timing a frame; false when every readback buffer is still in
    /// flight (the frame is not timed).
    pub(crate) fn begin(&mut self, encoder: &mut wgpu::CommandEncoder) -> bool {
        self.current = self
            .slots
            .iter()
            .position(|s| s.state.load(Ordering::Acquire) == FREE);
        if let Ok(mut log) = self.details.lock() {
            log.spans.clear();
            log.draws.clear();
            log.timed = 0;
            log.next = if self.at_passes { 0 } else { MARKS };
            log.passes = PassLog::default();
        }
        if self.current.is_some() {
            self.write(encoder, 0);
        }
        self.current.is_some()
    }

    /// Marks the end of pass group `group` (0-based, see
    /// [`GPU_PASS_GROUPS`]).
    pub(crate) fn mark(&self, encoder: &mut wgpu::CommandEncoder, group: usize) {
        if self.current.is_none() || group >= GPU_PASS_GROUPS.len() {
            return;
        }
        if self.at_passes {
            if let Ok(mut log) = self.details.lock() {
                log.passes.group_ends[group] = log.passes.count;
            }
        } else {
            self.write(encoder, group as u32 + 1);
        }
    }

    /// Ends the frame: resolves the timestamps into the frame's readback
    /// buffer.
    pub(crate) fn end(&mut self, encoder: &mut wgpu::CommandEncoder) {
        let Some(i) = self.current.take() else {
            return;
        };
        if self.at_passes {
            let passes = match self.details.get_mut() {
                Ok(log) => std::mem::take(&mut log.passes),
                Err(_) => PassLog::default(),
            };
            // Every reserved pair was handed to a pass that wrote it.
            let written = 2 * passes.count;
            let slot = &mut self.slots[i];
            if written > 0 {
                encoder.resolve_query_set(&self.queries, 0..written, &self.resolve, 0);
                let bytes = u64::from(written) * u64::from(wgpu::QUERY_SIZE);
                encoder.copy_buffer_to_buffer(&self.resolve, 0, &slot.buffer, 0, bytes);
            }
            slot.passes = passes;
            slot.queries = written;
            slot.state.store(ENCODED, Ordering::Release);
            return;
        }
        let (spans, draws, used) = match self.details.get_mut() {
            Ok(log) => (
                std::mem::take(&mut log.spans),
                std::mem::take(&mut log.draws),
                log.next.max(MARKS),
            ),
            Err(_) => (Vec::new(), Vec::new(), MARKS),
        };
        // Only the queries written this frame (detail and draw queries are
        // reserved in order and every reserved one is written).
        let written = if (spans.len() + draws.len()) * 2 == (used - MARKS) as usize {
            used
        } else {
            MARKS
        };
        let slot = &mut self.slots[i];
        encoder.resolve_query_set(&self.queries, 0..written, &self.resolve, 0);
        let bytes = u64::from(written) * u64::from(wgpu::QUERY_SIZE);
        encoder.copy_buffer_to_buffer(&self.resolve, 0, &slot.buffer, 0, bytes);
        (slot.details, slot.draws) = if written == used {
            (spans, draws)
        } else {
            (Vec::new(), Vec::new())
        };
        slot.queries = written;
        slot.state.store(ENCODED, Ordering::Release);
    }

    /// Requests the mapping of buffers whose frame was submitted. Call
    /// after the queue submission that carries the frame.
    pub(crate) fn after_submit(&mut self) {
        for slot in &self.slots {
            if slot.state.load(Ordering::Acquire) != ENCODED {
                continue;
            }
            slot.state.store(MAPPING, Ordering::Release);
            let state = Arc::clone(&slot.state);
            slot.buffer
                .map_async(wgpu::MapMode::Read, .., move |result| {
                    let next = if result.is_ok() { READY } else { FAILED };
                    state.store(next, Ordering::Release);
                });
        }
    }

    /// Reads finished measurements without waiting for the GPU.
    pub(crate) fn collect(&mut self, ctx: &GpuContext) {
        if self
            .slots
            .iter()
            .any(|s| s.state.load(Ordering::Acquire) == MAPPING)
        {
            // Non-blocking: runs the map callbacks of finished work.
            let _ = ctx.device.poll(wgpu::PollType::Poll);
        }
        for slot in &mut self.slots {
            match slot.state.load(Ordering::Acquire) {
                READY => {
                    let bytes = u64::from(slot.queries) * u64::from(wgpu::QUERY_SIZE);
                    let ticks: Option<Vec<u64>> =
                        slot.buffer.get_mapped_range(..bytes).ok().map(|mapped| {
                            mapped
                                .as_chunks::<8>()
                                .0
                                .iter()
                                .map(|b| u64::from_le_bytes(*b))
                                .collect()
                        });
                    slot.buffer.unmap();
                    if let Some(ticks) = ticks {
                        self.latest = Some(if self.at_passes {
                            let (measurement, last) =
                                pass_timings(&ticks, &slot.passes, self.floor, self.period_ns);
                            self.floor = self.floor.max(last);
                            measurement
                        } else {
                            Measurement {
                                groups: timings(&ticks, self.period_ns),
                                details: detail_timings(&ticks, &slot.details, self.period_ns),
                                draws: self
                                    .draws
                                    .then(|| draw_timings(&ticks, &slot.draws, self.period_ns)),
                            }
                        });
                    }
                    slot.state.store(FREE, Ordering::Release);
                }
                FAILED => slot.state.store(FREE, Ordering::Release),
                _ => {}
            }
        }
    }

    /// The most recent measurement.
    pub(crate) fn latest(&self) -> Option<&Measurement> {
        self.latest.as_ref()
    }
}

fn ms(ticks: u64, period_ns: f32) -> f32 {
    (ticks as f64 * f64::from(period_ns) / 1.0e6) as f32
}

/// Milliseconds of the measured details: each span's start and end query
/// (ticks of `period_ns`, backwards counts as zero). A detail timed in
/// several spans (the forward pass split around the reflection history
/// times "Sky & fog" in both halves) reports their sum, in the order of its
/// first span.
pub(crate) fn detail_timings(
    ticks: &[u64],
    spans: &[(usize, u32)],
    period_ns: f32,
) -> Vec<PassTiming> {
    let mut out: Vec<(usize, PassTiming)> = Vec::new();
    for &(detail, start) in spans {
        let (Some((name, _)), Some(a), Some(b)) = (
            GPU_DETAILS.get(detail),
            ticks.get(start as usize),
            ticks.get(start as usize + 1),
        ) else {
            continue;
        };
        let t = ms(b.saturating_sub(*a), period_ns);
        match out.iter_mut().find(|(d, _)| *d == detail) {
            Some((_, p)) => p.ms += t,
            None => out.push((detail, PassTiming { name, ms: t })),
        }
    }
    out.into_iter().map(|(_, p)| p).collect()
}

/// Milliseconds of the timed draws (each its own start and end query),
/// costliest first; draws whose queries were not resolved are left out.
pub(crate) fn draw_timings(
    ticks: &[u64],
    draws: &[(DrawInfo, u32)],
    period_ns: f32,
) -> Vec<DrawTiming> {
    let mut out: Vec<DrawTiming> = draws
        .iter()
        .filter_map(|&(info, start)| {
            let a = ticks.get(start as usize)?;
            let b = ticks.get(start as usize + 1)?;
            Some(DrawTiming {
                mesh: info.mesh,
                label: String::new(),
                instances: info.instances,
                triangles: info.triangles,
                transparent: info.transparent,
                ms: ms(b.saturating_sub(*a), period_ns),
            })
        })
        .collect();
    // Stable: equal times keep frame order.
    out.sort_by(|a, b| b.ms.total_cmp(&a.ms));
    out
}

/// A frame timed at pass boundaries (see the module docs): the groups and
/// details from each pass's beginning and end (`ticks[2i]`, `ticks[2i + 1]`),
/// and the frame's latest timestamp. Samples not newer than `floor` (the
/// latest timestamp of an earlier frame) are left over from that frame and
/// ignored, as are 0 and `u64::MAX` (never sampled); if every sample is that
/// old, the timestamps restarted and `floor` is not applied.
fn pass_timings(ticks: &[u64], log: &PassLog, floor: u64, period_ns: f32) -> (Measurement, u64) {
    let passes = (log.count as usize).min(ticks.len() / 2);
    let sample = |i: usize, floor: u64| {
        ticks
            .get(i)
            .copied()
            .filter(|&t| t > floor && t != u64::MAX)
    };
    let floor = if (0..2 * passes).any(|i| sample(i, floor).is_some()) {
        floor
    } else {
        0
    };
    let begin = |p: usize| sample(2 * p, floor);
    let end = |p: usize| sample(2 * p + 1, floor);
    // The frame starts when its first sampled pass begins.
    let start = (0..passes).find_map(begin);
    let mut groups = Vec::with_capacity(GPU_PASS_GROUPS.len());
    // The latest end so far: a group ends once every pass before its end
    // has ended.
    let mut reached = start;
    let mut pass = 0;
    for (g, name) in GPU_PASS_GROUPS.iter().enumerate() {
        let group_end = (log.group_ends[g] as usize).clamp(pass, passes);
        let before = reached;
        for p in pass..group_end {
            if let Some(e) = end(p) {
                reached = Some(reached.map_or(e, |r| r.max(e)));
            }
        }
        pass = group_end;
        let d = match (before, reached) {
            (Some(a), Some(b)) => b.saturating_sub(a),
            _ => 0,
        };
        groups.push(PassTiming {
            name,
            ms: ms(d, period_ns),
        });
    }
    let mut details: Vec<(usize, PassTiming)> = Vec::new();
    for &(detail, from, to) in &log.details {
        let (from, to) = (from as usize, (to as usize).min(passes));
        let Some((name, _)) = GPU_DETAILS.get(detail) else {
            continue;
        };
        let first = (from..to).filter_map(begin).min();
        let last = (from..to).filter_map(end).max();
        let (Some(a), Some(b)) = (first, last) else {
            continue;
        };
        let t = ms(b.saturating_sub(a), period_ns);
        match details.iter_mut().find(|(d, _)| *d == detail) {
            Some((_, p)) => p.ms += t,
            None => details.push((detail, PassTiming { name, ms: t })),
        }
    }
    let last = (0..passes).filter_map(end).max().unwrap_or(0);
    let measurement = Measurement {
        groups,
        details: details.into_iter().map(|(_, p)| p).collect(),
        draws: None,
    };
    (measurement, last)
}

/// Per-group milliseconds from consecutive timestamps (ticks of
/// `period_ns`). Timestamps that go backwards (some drivers reset them
/// between submissions) count as zero.
pub(crate) fn timings(ticks: &[u64], period_ns: f32) -> Vec<PassTiming> {
    GPU_PASS_GROUPS
        .iter()
        .enumerate()
        .map(|(i, name)| {
            let d = match (ticks.get(i), ticks.get(i + 1)) {
                (Some(a), Some(b)) => b.saturating_sub(*a),
                _ => 0,
            };
            PassTiming {
                name,
                ms: ms(d, period_ns),
            }
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn counters_sum_draws_and_triangles() {
        let c = DrawCounter::default();
        c.add(36, 10);
        c.add(6, 1);
        c.add_slim();
        c.add_facing_culled(7);
        assert_eq!(c.get(), (2, 122, 1, 7));
        c.reset();
        assert_eq!(c.get(), (0, 0, 0, 0));
    }

    #[test]
    fn timings_are_differences_of_timestamps() {
        let ticks: Vec<u64> = vec![1000, 2000, 2000, 2500, 6500, 6500, 7000, 9000];
        let t = timings(&ticks, 1000.0);
        assert_eq!(t.len(), GPU_PASS_GROUPS.len());
        assert_eq!(t[0].name, "Shadows");
        assert!((t[0].ms - 1.0).abs() < 1e-6);
        assert_eq!(t[1].ms, 0.0);
        assert!((t[3].ms - 4.0).abs() < 1e-6);
        let stats = FrameStats {
            gpu_passes: Some(t),
            ..FrameStats::default()
        };
        assert!((stats.gpu_total_ms().unwrap() - 8.0).abs() < 1e-5);
        // Backwards timestamps and missing ones are zero, never negative.
        let t = timings(&[5, 3], 1.0);
        assert!(t.iter().all(|p| p.ms == 0.0));
    }

    #[test]
    fn details_are_their_own_start_and_end() {
        let mut ticks = vec![0u64; MARKS as usize];
        // Cascade 2 then the local shadows, then a span past the end.
        ticks.extend([100, 400, 400, 1400]);
        let spans = [
            (DETAIL_CASCADE + 1, MARKS),
            (DETAIL_LOCAL_SHADOWS, MARKS + 2),
            (DETAIL_OPAQUE, MARKS + 4),
        ];
        let d = detail_timings(&ticks, &spans, 1000.0);
        assert_eq!(d.len(), 2, "the unresolved span is left out");
        assert_eq!(d[0].name, "Shadow cascade 2");
        assert!((d[0].ms - 0.3).abs() < 1e-6);
        assert_eq!(d[1].name, "Local light shadows");
        assert!((d[1].ms - 1.0).abs() < 1e-6);
        assert!(GPU_DETAILS.iter().all(|(_, g)| *g < GPU_PASS_GROUPS.len()));
        assert_eq!(GPU_DETAILS[DETAIL_OPAQUE].0, "Opaque draws");
        assert_eq!(
            GPU_DETAILS
                .iter()
                .filter(|(n, _)| n.starts_with("Shadow cascade"))
                .count(),
            crate::shadow::MAX_CASCADES
        );
    }

    #[test]
    fn draws_are_ranked_by_their_own_span() {
        let info = |i: u32, transparent| DrawInfo {
            mesh: crate::frame::MeshHandle {
                index: i,
                generation: 0,
            },
            instances: i + 1,
            triangles: 12,
            transparent,
        };
        let mut ticks = vec![0u64; MARKS as usize];
        ticks.extend([100, 200, 200, 900, 900, 900, 1000, 1300]);
        let draws = [
            (info(0, false), MARKS),
            (info(1, false), MARKS + 2),
            (info(2, false), MARKS + 4),
            (info(3, true), MARKS + 6),
            (info(4, true), MARKS + 8),
        ];
        let d = draw_timings(&ticks, &draws, 1000.0);
        assert_eq!(d.len(), 4, "the unresolved draw is left out");
        let order: Vec<u32> = d.iter().map(|t| t.mesh.index).collect();
        assert_eq!(order, [1, 3, 0, 2]);
        assert!((d[0].ms - 0.7).abs() < 1e-6);
        assert!(d[1].transparent && !d[0].transparent);
        assert_eq!(d[0].instances, 2);
        assert_eq!(d[3].ms, 0.0);
        assert!(d.iter().all(|t| t.label.is_empty()));
    }

    #[test]
    fn a_detail_timed_twice_reports_the_sum() {
        let mut ticks = vec![0u64; MARKS as usize];
        ticks.extend([100, 300, 300, 350, 1000, 1500]);
        let spans = [
            (DETAIL_OPAQUE + 2, MARKS),
            (DETAIL_OPAQUE + 3, MARKS + 2),
            (DETAIL_OPAQUE + 2, MARKS + 4),
        ];
        let d = detail_timings(&ticks, &spans, 1000.0);
        assert_eq!(d.len(), 2);
        assert_eq!(d[0].name, "Sky & fog");
        assert!((d[0].ms - 0.7).abs() < 1e-6);
        assert_eq!(d[1].name, "Transparent draws");
        assert!((d[1].ms - 0.05).abs() < 1e-6);
    }

    #[test]
    fn pass_boundaries_give_groups_and_details() {
        // Five passes (begin, end) in ticks of 1 µs: two shadow cascades,
        // the prepass, then (no AO pass) the forward pass and a post pass
        // that overlaps it a little. The tone map group has no pass.
        let ticks = vec![
            1000, 1200, // cascade 1
            1250, 1500, // cascade 2
            1500, 2500, // prepass
            2600, 6600, // forward
            6500, 7000, // post
        ];
        let log = PassLog {
            count: 5,
            group_ends: [2, 3, 3, 4, 4, 5, 5],
            details: vec![(DETAIL_CASCADE, 0, 1), (DETAIL_CASCADE + 1, 1, 2)],
        };
        let (m, last) = pass_timings(&ticks, &log, 0, 1000.0);
        assert_eq!(last, 7000);
        let ms: Vec<f32> = m.groups.iter().map(|g| g.ms).collect();
        let want = [0.5, 1.0, 0.0, 4.1, 0.0, 0.4, 0.0];
        for (got, want) in ms.iter().zip(want) {
            assert!((got - want).abs() < 1e-6, "{ms:?}");
        }
        assert_eq!(m.groups[0].name, "Shadows");
        assert_eq!(m.details.len(), 2);
        assert_eq!(m.details[0].name, "Shadow cascade 1");
        assert!((m.details[0].ms - 0.2).abs() < 1e-6);
        assert!((m.details[1].ms - 0.25).abs() < 1e-6);
        assert!(m.draws.is_none());

        // Samples a pass did not take keep an earlier frame's value (not
        // newer than the floor) or were never written (0, u64::MAX): they
        // are skipped, and the frame starts at its first real sample.
        let mut stale = ticks.clone();
        stale[0] = 900; // cascade 1 began in an older frame
        stale[3] = 0; // cascade 2 never ended
        stale[9] = u64::MAX; // nor did the post pass
        let (m, last) = pass_timings(&stale, &log, 950, 1000.0);
        assert_eq!(last, 6600);
        let ms: Vec<f32> = m.groups.iter().map(|g| g.ms).collect();
        // From cascade 2's beginning (1250) to cascade 1's end (1200 is
        // before it: the group ends at 1250, then the prepass at 2500).
        let want = [0.0, 1.25, 0.0, 4.1, 0.0, 0.0, 0.0];
        for (got, want) in ms.iter().zip(want) {
            assert!((got - want).abs() < 1e-6, "{ms:?}");
        }
        assert_eq!(m.details.len(), 0, "neither cascade has both ends");

        // Timestamps that restarted (all below the floor) are still read.
        let (m, _) = pass_timings(&ticks, &log, 1_000_000, 1000.0);
        assert!((m.groups[3].ms - 4.1).abs() < 1e-6);
        // More passes logged than resolved: only the resolved ones count.
        let short = PassLog { count: 9, ..log };
        let (m, _) = pass_timings(&ticks[..4], &short, 0, 1000.0);
        assert!((m.groups[0].ms - 0.5).abs() < 1e-6);
        assert!(m.groups[1..].iter().all(|g| g.ms == 0.0));
    }
}
