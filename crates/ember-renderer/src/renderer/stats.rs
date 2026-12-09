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
//! timestamps inside passes (`TIMESTAMP_QUERY_INSIDE_PASSES`, not with
//! marker passes). Detail timestamps go into the same query set after the
//! group marks; a frame only resolves the ones it wrote.
//!
//! Timestamps go straight into the command encoder where the device has
//! `TIMESTAMP_QUERY_INSIDE_ENCODERS`. Devices with only `TIMESTAMP_QUERY`
//! (Apple's Metal among them) sample at pass boundaries, so there each
//! mark is an empty compute pass whose `timestamp_writes` records the time
//! it begins: the same readings at the same points of the frame. Without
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
    "Ambient occlusion",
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
    /// GPU time per pass group of a recent frame, or `None` when the device
    /// cannot measure it (or no measurement has arrived yet).
    pub gpu_passes: Option<Vec<PassTiming>>,
    /// GPU time of the passes inside the groups that frame drew, in frame
    /// order ([`GPU_DETAILS`]: each shadow cascade, the local-light shadow
    /// atlas and, where the device times inside passes, the forward pass's
    /// draw groups); `None` with `gpu_passes`.
    pub gpu_details: Option<Vec<PassTiming>>,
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
}

impl DrawCounter {
    /// Starts a new frame.
    pub(crate) fn reset(&self) {
        self.draws.store(0, Ordering::Relaxed);
        self.triangles.store(0, Ordering::Relaxed);
    }

    /// Counts one draw of `instances` instances of `index_count` indices.
    pub(crate) fn add(&self, index_count: u32, instances: u32) {
        self.draws.fetch_add(1, Ordering::Relaxed);
        self.triangles.fetch_add(
            u64::from(index_count / 3) * u64::from(instances),
            Ordering::Relaxed,
        );
    }

    /// The counts so far.
    pub(crate) fn get(&self) -> (u32, u64) {
        (
            self.draws.load(Ordering::Relaxed),
            self.triangles.load(Ordering::Relaxed),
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
    /// How many queries the frame resolved.
    queries: u32,
}

/// The details a frame being encoded measured (written while the passes
/// are recorded through a shared reference, read when the frame ends).
#[derive(Debug, Default)]
struct DetailLog {
    /// (detail, start query index), in frame order.
    spans: Vec<(usize, u32)>,
    /// The next free query index.
    next: u32,
}

/// Whether the renderer measures GPU time per pass group.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum GpuTiming {
    /// No timestamp queries (the default; what a shipped game uses).
    #[default]
    Off,
    /// Timestamps the best way the device supports: inside the command
    /// encoder, or through marker passes where the device only samples at
    /// pass boundaries.
    On,
    /// Always through marker passes (what devices without
    /// `TIMESTAMP_QUERY_INSIDE_ENCODERS` use; selectable so that path is
    /// tested on every machine).
    PassMarkers,
}

/// GPU timestamp queries between pass groups (see the module docs).
#[derive(Debug)]
pub(crate) struct GpuTimer {
    queries: wgpu::QuerySet,
    resolve: wgpu::Buffer,
    slots: Vec<Slot>,
    /// Nanoseconds per timestamp tick.
    period_ns: f32,
    /// Whether timestamps are written through marker passes.
    markers: bool,
    /// Whether timestamps can be written inside render passes.
    inside_passes: bool,
    /// The slot the frame being encoded writes into.
    current: Option<usize>,
    /// The details of the frame being encoded.
    details: std::sync::Mutex<DetailLog>,
    latest: Option<(Vec<PassTiming>, Vec<PassTiming>)>,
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

    /// A timer in `mode`, or `None` when timing is off or the device cannot
    /// write timestamps at all.
    pub(crate) fn new(ctx: &GpuContext, mode: GpuTiming) -> Option<Self> {
        let features = ctx.device.features();
        if mode == GpuTiming::Off || !features.contains(wgpu::Features::TIMESTAMP_QUERY) {
            return None;
        }
        let markers = mode == GpuTiming::PassMarkers
            || !features.contains(wgpu::Features::TIMESTAMP_QUERY_INSIDE_ENCODERS);
        let inside_passes =
            !markers && features.contains(wgpu::Features::TIMESTAMP_QUERY_INSIDE_PASSES);
        let count = MARKS + DETAIL_QUERIES;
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
                queries: 0,
            })
            .collect();
        Some(Self {
            queries,
            resolve,
            slots,
            period_ns: ctx.queue.get_timestamp_period(),
            markers,
            inside_passes,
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
        if start + 2 > MARKS + DETAIL_QUERIES {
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
        let mark = self.reserve(detail)?;
        self.write(encoder, mark.start);
        Some(mark)
    }

    /// Ends a detail started with [`Self::detail_start`].
    pub(crate) fn detail_end(&self, encoder: &mut wgpu::CommandEncoder, mark: Option<DetailMark>) {
        if let Some(mark) = mark {
            self.write(encoder, mark.start + 1);
            self.finish(mark);
        }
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

    /// Whether this timer writes through marker passes.
    pub(crate) fn uses_markers(&self) -> bool {
        self.markers
    }

    /// Writes timestamp `index` at this point of the encoder.
    fn write(&self, encoder: &mut wgpu::CommandEncoder, index: u32) {
        if self.markers {
            // An empty compute pass that samples the time it begins.
            let _pass = encoder.begin_compute_pass(&wgpu::ComputePassDescriptor {
                label: Some("ember gpu timing mark"),
                timestamp_writes: Some(wgpu::ComputePassTimestampWrites {
                    query_set: &self.queries,
                    beginning_of_pass_write_index: Some(index),
                    end_of_pass_write_index: None,
                }),
            });
        } else {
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
            log.next = MARKS;
        }
        if self.current.is_some() {
            self.write(encoder, 0);
        }
        self.current.is_some()
    }

    /// Marks the end of pass group `group` (0-based, see
    /// [`GPU_PASS_GROUPS`]).
    pub(crate) fn mark(&self, encoder: &mut wgpu::CommandEncoder, group: usize) {
        if self.current.is_some() && (group as u32) < MARKS - 1 {
            self.write(encoder, group as u32 + 1);
        }
    }

    /// Ends the frame: resolves the timestamps into the frame's readback
    /// buffer.
    pub(crate) fn end(&mut self, encoder: &mut wgpu::CommandEncoder) {
        let Some(i) = self.current.take() else {
            return;
        };
        let (spans, used) = match self.details.get_mut() {
            Ok(log) => (std::mem::take(&mut log.spans), log.next.max(MARKS)),
            Err(_) => (Vec::new(), MARKS),
        };
        // Only the queries written this frame (detail queries are reserved
        // in order and every reserved one is written).
        let written = if spans.len() * 2 == (used - MARKS) as usize {
            used
        } else {
            MARKS
        };
        let slot = &mut self.slots[i];
        encoder.resolve_query_set(&self.queries, 0..written, &self.resolve, 0);
        let bytes = u64::from(written) * u64::from(wgpu::QUERY_SIZE);
        encoder.copy_buffer_to_buffer(&self.resolve, 0, &slot.buffer, 0, bytes);
        slot.details = if written == used { spans } else { Vec::new() };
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
                        self.latest = Some((
                            timings(&ticks, self.period_ns),
                            detail_timings(&ticks, &slot.details, self.period_ns),
                        ));
                    }
                    slot.state.store(FREE, Ordering::Release);
                }
                FAILED => slot.state.store(FREE, Ordering::Release),
                _ => {}
            }
        }
    }

    /// The most recent measurement: the groups and the details.
    pub(crate) fn latest(&self) -> Option<(Vec<PassTiming>, Vec<PassTiming>)> {
        self.latest.clone()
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
        assert_eq!(c.get(), (2, 122));
        c.reset();
        assert_eq!(c.get(), (0, 0));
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
}
