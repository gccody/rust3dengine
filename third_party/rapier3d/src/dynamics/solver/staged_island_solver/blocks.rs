// Added for Ember: see third_party/README.md.
//! Block layout: a contact layout for dense islands (a pile spawned into one spot), whose color
//! layout needs hundreds of colors.
//!
//! Every color of the color layout is one synchronised stage, so a pass over a pile in which
//! each body touches hundreds of others costs hundreds of stage synchronisations, each moving
//! every body's velocity to another core. 500 cylinders spawned into one spot touch all 499
//! others (124,750 pairs): at least 499 colors whatever the coloring, ~7,700 stages a step.
//!
//! The block layout cuts each island's bodies into `G` groups (`G` odd, from the island's
//! size alone) and its contacts into blocks, one per pair of groups (and one per group for
//! the contacts inside it). Blocks that share no group run in parallel, and one worker solves
//! each block whole. With `G` odd the blocks form `G` rounds (a round-robin tournament: round
//! `r` holds the blocks `(i, j)` with `i + j ≡ r (mod G)`, the group left over playing its own
//! block), so a pass is `G` stages instead of hundreds. Islands are independent: their rounds
//! share the stages, and islands too small to split are spread over the stages by load.
//!
//! Inside a block, the contacts are ordered like a round-robin schedule of its bodies, colored
//! greedily in that order and packed into SIMD chunks of body-disjoint lanes; the chunks run
//! in sequence, so a chunk may mix colors, and a complete block packs into the fewest chunks
//! possible (500 cylinders: 31,237 chunks against the color layout's 31,403). This changes
//! the Gauss–Seidel order against the color layout, so the choice must not depend on the
//! number of workers: the layout and the decision to use it depend only on the step's
//! contacts (the cost model assumes [`LAYOUT_REF_WORKERS`]), and a step solves the same on any
//! number of threads. Steps that do not use it are solved exactly as before.

use crate::alloc_prelude::*;
use core::ops::Range;

use crate::dynamics::solver::manifold_store::ManifoldStore;
use crate::dynamics::solver::solver_contact_graph::{ContactRef, SolverContactGraph};
use crate::geometry::contact_pair::SOLVER_COLOR_OVERFLOW;
use parry::math::SIMD_WIDTH;

use super::units::STAGE_COST_CHUNKS;
use super::{ChunkSegment, LAYOUT_REF_WORKERS};

/// The color layout must need at least this many colors (parallel stages or serial tail) for
/// blocks to be considered: below, its stages are few, or its colors small.
const MIN_COLORS: usize = 32;
/// Some body must be in at least this many contacts for blocks to be considered (see
/// `lay_out`).
const MIN_DEGREE: usize = 16;
/// Bodies per group the split aims for: a block of two 8-body groups holds up to 64
/// contacts, 16 full chunks.
const MIN_GROUP_BODIES: usize = 8;
/// At most this many groups per island (a pass's stage count).
const MAX_GROUPS: usize = 63;
/// Open chunks the packer tries before starting a new one.
const PACK_WINDOW: usize = 4;
/// "No body" (a fixed body's side of a contact), "no island", "no group".
const NONE: u32 = u32::MAX;

/// A contact to lay out: its ref, its solver bodies, and their ids local to its block.
#[derive(Copy, Clone)]
struct Entry {
    r: ContactRef,
    ids: [u32; 2],
    local: [u32; 2],
}

impl Entry {
    const EMPTY: Entry = Entry {
        r: ContactRef::PADDING,
        ids: [NONE; 2],
        local: [NONE; 2],
    };
}

/// The block layout of a step and its workspaces (kept across steps for their memory).
#[derive(Default)]
pub(super) struct BlockLayout {
    /// The chunk-id range of each block, stage by stage. Empty when the step uses another
    /// layout.
    pub(super) units: Vec<Range<usize>>,
    /// The range of `units` of each stage, in execution order.
    pub(super) stages: Vec<Range<usize>>,
    /// The packed chunks' lanes: each block's chunks start at four lanes per contact of the
    /// blocks before it (room for one chunk per contact; unused lanes are padding). The
    /// layout's segments point into it.
    lanes: Vec<ContactRef>,
    /// Workspace: every contact in the color layout's order.
    entries: Vec<Entry>,
    /// Workspace: the block of each entry.
    entry_block: Vec<u32>,
    /// Workspace: the entries sorted by block.
    sorted: Vec<Entry>,
    /// Workspace: union-find parent of each solver body slot.
    parent: Vec<u32>,
    /// Workspace: per body slot, its rank in its island (in slot order; `NONE` if it has no
    /// contact), then its rank in its group.
    rank: Vec<u32>,
    /// Workspace: per body slot, its island's first block slot and group count.
    body_island: Vec<(u32, u32)>,
    /// Workspace: per body slot, its group.
    body_group: Vec<u32>,
    /// Workspace: per root slot, the island's body count.
    island_bodies: Vec<u32>,
    /// Workspace: per root slot, the island's ref count.
    island_refs: Vec<u32>,
    /// Workspace: per root slot, the island's first block slot.
    island_base: Vec<u32>,
    /// Workspace: per block slot, its ref count.
    block_refs: Vec<u32>,
    /// Workspace: per block slot, its stage.
    block_stage: Vec<u32>,
    /// Workspace: per block slot, its first entry in `sorted`.
    block_start: Vec<u32>,
    /// Workspace: the nonempty block slots in execution order.
    order: Vec<u32>,
    /// Workspace: the chunk count of each block of `order`.
    block_chunks: Vec<u32>,
    /// Workspace: the per-body degree of the overflow color's contacts, then of all contacts.
    degree: Vec<u32>,
}

fn find(parent: &mut [u32], mut x: u32) -> u32 {
    while parent[x as usize] != x {
        let grandparent = parent[parent[x as usize] as usize];
        parent[x as usize] = grandparent;
        x = grandparent;
    }
    x
}

/// The group count of an island of `bodies` bodies: odd (see the module docs), about
/// [`MIN_GROUP_BODIES`] bodies each, at most [`MAX_GROUPS`].
fn group_count(bodies: usize) -> usize {
    let g = (bodies / MIN_GROUP_BODIES).clamp(1, MAX_GROUPS);
    if g % 2 == 0 { g - 1 } else { g }
}

/// Runs `f` on every entry with its manifold (one random read each), on the thread pool when
/// there are many.
fn for_each_manifold(
    entries: &mut [Entry],
    store: &ManifoldStore,
    f: impl Fn(&mut Entry, &crate::geometry::ContactManifold) + Sync + Send,
) {
    let run = |entries: &mut [Entry]| {
        for entry in entries {
            let manifold = store.get(entry.r);
            f(entry, manifold);
        }
    };
    #[cfg(feature = "parallel")]
    if entries.len() >= 8192 {
        use rayon::prelude::*;
        entries.par_chunks_mut(4096).for_each(run);
        return;
    }
    run(entries);
}

impl BlockLayout {
    /// Lays the step's contacts (the persistent color buckets of `graph`) out in blocks when
    /// that is estimated to be cheaper than the color layout (colors of fewer than
    /// `min_color_chunks` chunks join a serial tail) and than solving whole islands per
    /// worker. The decision depends only on the contacts, never on the number of workers. On
    /// success, `segments` holds the block layout, `self.units` and `self.stages` its blocks
    /// and stages, and the chunk count is returned; otherwise `self.units` is empty and the
    /// caller builds the color layout.
    pub(super) fn lay_out(
        &mut self,
        segments: &mut Vec<ChunkSegment>,
        graph: &SolverContactGraph,
        store: &ManifoldStore,
        min_color_chunks: usize,
    ) -> Option<usize> {
        self.units.clear();
        self.stages.clear();
        let workers = LAYOUT_REF_WORKERS;

        // The persistent colors' share of the color layout's cost (in solved chunks, on
        // `LAYOUT_REF_WORKERS` workers: stages spread their chunks, the serial tail runs on
        // one), and the overflow color, whose refs may share bodies.
        let mut colors = 0;
        let mut color_cost = STAGE_COST_CHUNKS;
        let mut overflow: &[ContactRef] = &[];
        for (color, refs) in graph.buckets() {
            if color == SOLVER_COLOR_OVERFLOW {
                overflow = refs;
                continue;
            }
            colors += 1;
            let chunks = refs.len().div_ceil(SIMD_WIDTH);
            if chunks >= min_color_chunks {
                color_cost += chunks.div_ceil(workers) + STAGE_COST_CHUNKS;
            } else {
                color_cost += chunks;
            }
        }
        if colors + overflow.len() < MIN_COLORS {
            return None;
        }

        // The overflow's refs first (with its filter: `color_manifold_refs` drops refs between
        // fixed bodies and refs without active contacts), to estimate its colors from the
        // largest number of its refs a body is in. One random read per ref, on the pool.
        self.entries.clear();
        self.entries
            .extend(overflow.iter().map(|&r| Entry { r, ..Entry::EMPTY }));
        for_each_manifold(&mut self.entries, store, |entry, manifold| {
            if manifold.data.num_active_contacts() > 0 {
                entry.ids = manifold.data.solver_body_ids;
            }
        });
        self.entries.retain(|e| e.ids != [NONE; 2]);
        let num_slots = max_slot(&self.entries);
        self.degree.clear();
        self.degree.resize(num_slots, 0);
        for entry in &self.entries {
            for id in entry.ids {
                if id != NONE {
                    self.degree[id as usize] += 1;
                }
            }
        }
        // At least as many colors as the busiest body's refs, about evenly filled.
        let overflow_colors = self.degree.iter().max().copied().unwrap_or(0) as usize;
        colors += overflow_colors;
        if overflow_colors > 0 {
            let chunks = self.entries.len().div_ceil(overflow_colors * SIMD_WIDTH);
            if chunks >= min_color_chunks {
                color_cost += overflow_colors * (chunks.div_ceil(workers) + STAGE_COST_CHUNKS);
            } else {
                color_cost += self.entries.len().div_ceil(SIMD_WIDTH);
            }
        }
        if colors < MIN_COLORS {
            return None;
        }

        // Then the persistent colors' refs, in front, in the color layout's order.
        let num_overflow = self.entries.len();
        for (color, refs) in graph.buckets() {
            if color != SOLVER_COLOR_OVERFLOW {
                self.entries
                    .extend(refs.iter().map(|&r| Entry { r, ..Entry::EMPTY }));
            }
        }
        for_each_manifold(
            &mut self.entries[num_overflow..],
            store,
            |entry, manifold| {
                entry.ids = manifold.data.solver_body_ids;
            },
        );
        // Every body's contact count. When every body is in fewer than `MIN_DEGREE` contacts,
        // an island of `n` bodies holds at most `8n` contacts (`2n` chunks) but its blocks
        // take about `n / 8` stages (`4n` chunks of stage cost): whole islands or colors are
        // cheaper. Settled piles, whose persistent colors fragment, stop here.
        let num_slots = max_slot(&self.entries);
        self.degree.resize(num_slots, 0);
        for entry in &self.entries[num_overflow..] {
            for id in entry.ids {
                if id != NONE {
                    self.degree[id as usize] += 1;
                }
            }
        }
        if self.degree.iter().all(|&d| (d as usize) < MIN_DEGREE) {
            return None;
        }
        self.entries.rotate_left(num_overflow);

        // Islands: union-find over the solver bodies (any non-fixed one: two blocks of one
        // stage never share a body a lane writes).
        self.parent.clear();
        self.parent.extend(0..num_slots as u32);
        self.rank.clear();
        self.rank.resize(num_slots, NONE);
        for entry in &self.entries {
            let [a, b] = entry.ids;
            for id in [a, b] {
                if id != NONE {
                    self.rank[id as usize] = 0;
                }
            }
            if a != NONE && b != NONE {
                let (ra, rb) = (find(&mut self.parent, a), find(&mut self.parent, b));
                if ra != rb {
                    let (lo, hi) = (ra.min(rb), ra.max(rb));
                    self.parent[hi as usize] = lo;
                }
            }
        }
        // Each body's rank in its island, in slot order; roots are their island's smallest
        // slot, so islands come in slot order too.
        self.island_bodies.clear();
        self.island_bodies.resize(num_slots, 0);
        for id in 0..num_slots as u32 {
            if self.rank[id as usize] != NONE {
                let root = find(&mut self.parent, id);
                self.rank[id as usize] = self.island_bodies[root as usize];
                self.island_bodies[root as usize] += 1;
            }
        }
        // Each island's refs (a ref with a fixed body is its other body's island).
        self.island_refs.clear();
        self.island_refs.resize(num_slots, 0);
        for entry in &self.entries {
            let [a, b] = entry.ids;
            let body = if a != NONE { a } else { b };
            if body != NONE {
                let root = find(&mut self.parent, body);
                self.island_refs[root as usize] += 1;
            }
        }
        // Block slots: G² per island (the pairs `(lo, hi)`, `lo <= hi`, use some), then one
        // for the refs between fixed bodies.
        self.island_base.clear();
        self.island_base.resize(num_slots, NONE);
        let mut num_blocks = 0usize;
        let mut num_stages = 1usize;
        let mut largest_island = 0usize;
        for root in 0..num_slots {
            let n = self.island_bodies[root] as usize;
            if n > 0 && self.parent[root] == root as u32 {
                let g = group_count(n);
                self.island_base[root] = num_blocks as u32;
                num_blocks += g * g;
                num_stages = num_stages.max(g);
                largest_island = largest_island.max(self.island_refs[root] as usize);
            }
        }
        if num_stages == 1 {
            // No island is big enough to split: whole islands per worker (`units`) or colors.
            return None;
        }
        // Whole islands per worker cost the largest island alone or every ref spread evenly;
        // the blocks cost at least a stage per round of the largest island plus every ref
        // spread evenly. Most steps with many colors but sparse islands (settled piles, whose
        // persistent colors fragment) stop here, before the blocks are packed.
        let refs = self.entries.len();
        let unit_cost = largest_island
            .div_ceil(SIMD_WIDTH)
            .max(refs.div_ceil(SIMD_WIDTH * workers))
            + STAGE_COST_CHUNKS;
        let block_floor = num_stages * STAGE_COST_CHUNKS + refs.div_ceil(SIMD_WIDTH * workers);
        if block_floor >= color_cost.min(unit_cost) {
            return None;
        }
        let fixed_block = num_blocks;
        num_blocks += 1;
        // Each body's group (an even split of its island's ranks) and rank in it.
        self.body_island.clear();
        self.body_island.resize(num_slots, (NONE, 1));
        self.body_group.clear();
        self.body_group.resize(num_slots, NONE);
        for id in 0..num_slots {
            if self.rank[id] != NONE {
                let root = find(&mut self.parent, id as u32) as usize;
                let n = self.island_bodies[root] as usize;
                let g = group_count(n);
                let rank = self.rank[id] as usize;
                let group = rank * g / n;
                // The group's first rank: the smallest `r` with `r * g / n == group`.
                let group_start = (group * n).div_ceil(g);
                self.body_island[id] = (self.island_base[root], g as u32);
                self.body_group[id] = group as u32;
                self.rank[id] = (rank - group_start) as u32;
            }
        }

        // Each entry's block and its bodies' ids in it (twice their rank in their group, plus
        // one in the block's second group), in parallel; then each block's ref count.
        self.entry_block.clear();
        self.entry_block.resize(self.entries.len(), 0);
        {
            let (body_island, body_group, rank) = (&self.body_island, &self.body_group, &self.rank);
            let assign = |(entry, block): (&mut Entry, &mut u32)| {
                let [a, b] = entry.ids;
                let body = if a != NONE { a } else { b };
                if body == NONE {
                    *block = fixed_block as u32;
                    return;
                }
                let (base, g) = body_island[body as usize];
                // A contact with a fixed body belongs to its other body's group.
                let group = |id: u32| body_group[if id == NONE { body } else { id } as usize];
                let (ga, gb) = (group(a), group(b));
                let (lo, hi) = (ga.min(gb), ga.max(gb));
                *block = base + lo * g + hi;
                entry.local = [a, b].map(|id| {
                    if id == NONE {
                        NONE
                    } else {
                        rank[id as usize] * 2 + (body_group[id as usize] != lo) as u32
                    }
                });
            };
            #[cfg(feature = "parallel")]
            {
                use rayon::prelude::*;
                self.entries
                    .par_iter_mut()
                    .zip(self.entry_block.par_iter_mut())
                    .with_min_len(4096)
                    .for_each(assign);
            }
            #[cfg(not(feature = "parallel"))]
            self.entries
                .iter_mut()
                .zip(self.entry_block.iter_mut())
                .for_each(assign);
        }
        self.block_refs.clear();
        self.block_refs.resize(num_blocks, 0);
        for &block in &self.entry_block {
            self.block_refs[block as usize] += 1;
        }

        // Each block's stage: its round, or for islands too small to split (a single block),
        // the least loaded stage so far (in island order).
        self.block_stage.clear();
        self.block_stage.resize(num_blocks, NONE);
        self.block_stage[fixed_block] = 0;
        let mut load = vec![0usize; num_stages];
        let mut small_islands = false;
        for root in 0..num_slots {
            let base = self.island_base[root];
            if base == NONE {
                continue;
            }
            let g = group_count(self.island_bodies[root] as usize);
            small_islands |= g == 1;
            for lo in 0..g {
                for hi in lo..g {
                    let block = base as usize + lo * g + hi;
                    if g > 1 && self.block_refs[block] > 0 {
                        let stage = (lo + hi) % g;
                        self.block_stage[block] = stage as u32;
                        load[stage] += self.block_refs[block] as usize;
                    }
                }
            }
        }
        if small_islands {
            for root in 0..num_slots {
                let base = self.island_base[root];
                if base == NONE || group_count(self.island_bodies[root] as usize) != 1 {
                    continue;
                }
                let block = base as usize;
                let stage = (0..num_stages).min_by_key(|&s| load[s]).unwrap_or(0);
                load[stage] += self.block_refs[block] as usize;
                self.block_stage[block] = stage as u32;
            }
        }

        // Execution order: stage by stage, larger blocks first (stealing evens out the rest).
        self.order.clear();
        self.order
            .extend((0..num_blocks as u32).filter(|&b| self.block_refs[b as usize] > 0));
        let (block_stage, block_refs) = (&self.block_stage, &self.block_refs);
        self.order.sort_unstable_by_key(|&b| {
            (
                block_stage[b as usize],
                core::cmp::Reverse(block_refs[b as usize]),
                b,
            )
        });

        // Stable counting sort of the entries by block, in execution order.
        self.block_start.clear();
        self.block_start.resize(num_blocks, 0);
        let mut start = 0u32;
        for &b in &self.order {
            self.block_start[b as usize] = start;
            start += self.block_refs[b as usize];
        }
        self.sorted.clear();
        self.sorted.resize(self.entries.len(), Entry::EMPTY);
        for (entry, &block) in self.entries.iter().zip(&self.entry_block) {
            let at = &mut self.block_start[block as usize];
            self.sorted[*at as usize] = *entry;
            *at += 1;
        }

        // Pack each block's refs into chunks, in parallel: each block writes its chunks at the
        // start of its room in `lanes` (one chunk per ref at most).
        let total = self.sorted.len();
        if self.lanes.len() < total * SIMD_WIDTH {
            self.lanes.resize(total * SIMD_WIDTH, ContactRef::PADDING);
        }
        self.block_chunks.clear();
        self.block_chunks.resize(self.order.len(), 0);
        {
            type Job<'a> = (&'a [Entry], &'a mut [ContactRef], &'a mut u32);
            let mut jobs: Vec<Job> = Vec::with_capacity(self.order.len());
            let (mut entries, mut lanes) = (&self.sorted[..], &mut self.lanes[..]);
            for (&b, chunks) in self.order.iter().zip(self.block_chunks.iter_mut()) {
                let n = self.block_refs[b as usize] as usize;
                let (block, rest) = entries.split_at(n);
                let (room, rest_lanes) = core::mem::take(&mut lanes).split_at_mut(n * SIMD_WIDTH);
                entries = rest;
                lanes = rest_lanes;
                jobs.push((block, room, chunks));
            }
            let pack = |scratch: &mut PackScratch, job: &mut Job| {
                *job.2 = pack_block(job.0, scratch, job.1) as u32;
            };
            #[cfg(feature = "parallel")]
            {
                use rayon::prelude::*;
                jobs.par_iter_mut()
                    .with_min_len(16)
                    .for_each_init(PackScratch::default, pack);
            }
            #[cfg(not(feature = "parallel"))]
            {
                let mut scratch = PackScratch::default();
                jobs.iter_mut().for_each(|job| pack(&mut scratch, job));
            }
        }

        // The block layout's cost (a block runs on one worker), against the color layout's and
        // whole islands per worker (both estimated above).
        let mut block_cost = 0;
        let mut at = 0;
        while at < self.order.len() {
            let stage = self.block_stage[self.order[at] as usize];
            let (mut chunks, mut largest) = (0, 0);
            while at < self.order.len() && self.block_stage[self.order[at] as usize] == stage {
                let c = self.block_chunks[at] as usize;
                chunks += c;
                largest = largest.max(c);
                at += 1;
            }
            block_cost += largest.max(chunks.div_ceil(workers)) + STAGE_COST_CHUNKS;
        }
        if block_cost >= color_cost.min(unit_cost) {
            return None;
        }

        // The block layout: one segment per block, stage by stage.
        segments.clear();
        let mut first_chunk = 0usize;
        let mut room = 0usize;
        let mut stage = NONE;
        for (&b, &chunks) in self.order.iter().zip(&self.block_chunks) {
            if self.block_stage[b as usize] != stage {
                stage = self.block_stage[b as usize];
                let at = self.units.len();
                self.stages.push(at..at);
            }
            let chunks = chunks as usize;
            let lanes = &self.lanes[room..room + chunks * SIMD_WIDTH];
            segments.push(ChunkSegment {
                first_chunk: first_chunk as u32,
                refs: lanes.as_ptr(),
                len: lanes.len() as u32,
            });
            room += self.block_refs[b as usize] as usize * SIMD_WIDTH;
            self.units.push(first_chunk..first_chunk + chunks);
            first_chunk += chunks;
            if let Some(last) = self.stages.last_mut() {
                last.end = self.units.len();
            }
        }
        Some(first_chunk)
    }
}

/// One past the largest solver body slot of `entries`.
fn max_slot(entries: &[Entry]) -> usize {
    entries
        .iter()
        .flat_map(|e| e.ids)
        .filter(|&id| id != NONE)
        .max()
        .map_or(0, |id| id as usize + 1)
}

/// One chunk being packed: its lanes and their bodies.
#[derive(Copy, Clone)]
struct OpenChunk {
    lanes: [ContactRef; SIMD_WIDTH],
    bodies: [u32; SIMD_WIDTH * 2],
    len: usize,
}

impl OpenChunk {
    const EMPTY: OpenChunk = OpenChunk {
        lanes: [ContactRef::PADDING; SIMD_WIDTH],
        bodies: [NONE; SIMD_WIDTH * 2],
        len: 0,
    };

    fn admits(&self, [a, b]: [u32; 2]) -> bool {
        self.len < SIMD_WIDTH
            && self.bodies[..self.len * 2]
                .iter()
                .all(|&id| id == NONE || (id != a && id != b))
    }

    fn push(&mut self, r: ContactRef, [a, b]: [u32; 2]) {
        self.lanes[self.len] = r;
        self.bodies[self.len * 2] = a;
        self.bodies[self.len * 2 + 1] = b;
        self.len += 1;
    }
}

/// The workspaces of [`pack_block`].
#[derive(Default)]
struct PackScratch {
    masks: Vec<u64>,
    keys: Vec<u32>,
    first: Vec<u32>,
    second: Vec<u32>,
    counts: Vec<u32>,
}

/// Fills `order` with `0..keys.len()` sorted by key (stable), by counting (`keys` are below
/// `buckets`).
fn counting_order(keys: &[u32], buckets: usize, order: &mut Vec<u32>, counts: &mut Vec<u32>) {
    counts.clear();
    counts.resize(buckets + 1, 0);
    for &key in keys {
        counts[key as usize + 1] += 1;
    }
    for i in 0..buckets {
        counts[i + 1] += counts[i];
    }
    order.clear();
    order.resize(keys.len(), 0);
    for (i, &key) in keys.iter().enumerate() {
        let slot = &mut counts[key as usize];
        order[*slot as usize] = i as u32;
        *slot += 1;
    }
}

/// Packs one block's refs (`block`, in execution order) into SIMD chunks written to the start
/// of `out` (unused lanes padded) and returns their count. A block runs on one worker, chunk
/// after chunk, so any sequence of chunks with body-disjoint lanes is a valid order. The refs
/// are ordered like a round-robin schedule (by the sum of their bodies' ranks modulo the group
/// size: in a complete block, each sum is a matching), colored greedily in that order, then
/// streamed color by color into the first of the last [`PACK_WINDOW`] open chunks that has a
/// free lane and none of their bodies. Complete blocks pack into the fewest chunks possible.
fn pack_block(block: &[Entry], scratch: &mut PackScratch, out: &mut [ContactRef]) -> usize {
    let PackScratch {
        masks,
        keys,
        first,
        second,
        counts,
    } = scratch;
    let num_local = block
        .iter()
        .flat_map(|e| e.local)
        .filter(|&id| id != NONE)
        .max()
        .map_or(0, |id| id as usize + 1);
    // The largest group of the block (local ids are twice a body's rank, plus its side).
    let size = num_local.div_ceil(2).max(1);

    // The round-robin order: by the sum of the ranks (stable).
    keys.clear();
    keys.extend(block.iter().map(|e| {
        let [a, b] = e.local.map(|id| if id == NONE { 0 } else { id >> 1 });
        let (a, b) = match e.local {
            [NONE, _] => (b, b),
            [_, NONE] => (a, a),
            _ => (a, b),
        };
        (a + b) % size as u32
    }));
    counting_order(keys, size, first, counts);

    // Greedy coloring in that order, 64 colors per round: refs whose bodies used up a
    // round's colors wait for the next round. `keys` becomes each position's color.
    keys.clear();
    keys.resize(block.len(), NONE);
    let mut round = 0u32;
    let mut pending = block.len();
    while pending > 0 {
        masks.clear();
        masks.resize(num_local, 0);
        pending = 0;
        for (color, &i) in keys.iter_mut().zip(first.iter()) {
            if *color != NONE {
                continue;
            }
            let local = block[i as usize].local;
            let mask_of = |id: u32| if id == NONE { 0 } else { masks[id as usize] };
            let used = mask_of(local[0]) | mask_of(local[1]);
            if used == u64::MAX {
                pending += 1;
                continue;
            }
            let bit = used.trailing_ones();
            for id in local {
                if id != NONE {
                    masks[id as usize] |= 1 << bit;
                }
            }
            *color = round * 64 + bit;
        }
        round += 1;
    }
    // Color by color, in the round-robin order within a color.
    counting_order(keys, round as usize * 64, second, counts);

    // Stream the refs into chunks through a window of open chunks (`open[..num_open]`, oldest
    // first): full chunks leave it at once, and the oldest one when it overflows.
    let mut open = [OpenChunk::EMPTY; PACK_WINDOW];
    let mut num_open = 0;
    let mut num_chunks = 0;
    let mut emit = |chunk: &OpenChunk| {
        out[num_chunks * SIMD_WIDTH..(num_chunks + 1) * SIMD_WIDTH].copy_from_slice(&chunk.lanes);
        num_chunks += 1;
    };
    for &at in second.iter() {
        let Entry { r, ids, .. } = block[first[at as usize] as usize];
        let at = match open[..num_open].iter().position(|c| c.admits(ids)) {
            Some(at) => at,
            None => {
                if num_open == PACK_WINDOW {
                    emit(&open[0]);
                    open.rotate_left(1);
                    num_open -= 1;
                }
                open[num_open] = OpenChunk::EMPTY;
                num_open += 1;
                num_open - 1
            }
        };
        open[at].push(r, ids);
        if open[at].len == SIMD_WIDTH {
            emit(&open[at]);
            open[at..num_open].rotate_left(1);
            num_open -= 1;
        }
    }
    for chunk in &open[..num_open] {
        emit(chunk);
    }
    num_chunks
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A block between a group of `first` bodies (slots from 0) and one of `second` bodies
    /// (slots from 100; `second == 0`: the contacts inside the first group), keeping the
    /// contacts `keep` accepts. Contact `i` has edge `i`.
    fn block(first: u32, second: u32, mut keep: impl FnMut(u32, u32) -> bool) -> Vec<Entry> {
        let mut pairs = Vec::new();
        if second == 0 {
            for a in 0..first {
                for b in a + 1..first {
                    pairs.push(([a, b], [a * 2, b * 2]));
                }
            }
        } else {
            for a in 0..first {
                for b in 0..second {
                    pairs.push(([a, 100 + b], [a * 2, b * 2 + 1]));
                }
            }
        }
        pairs
            .into_iter()
            .filter(|(ids, _)| keep(ids[0], ids[1]))
            .enumerate()
            .map(|(i, (ids, local))| Entry {
                r: ContactRef {
                    edge: i as u32,
                    manifold: 0,
                },
                ids,
                local,
            })
            .collect()
    }

    /// Packs `block` and checks that every contact lands in exactly one lane and that no
    /// chunk has a body twice; returns the chunk count.
    fn pack(block: &[Entry]) -> usize {
        let mut out = vec![ContactRef::PADDING; block.len() * SIMD_WIDTH];
        let chunks = pack_block(block, &mut PackScratch::default(), &mut out);
        let mut seen = vec![0; block.len()];
        for chunk in out[..chunks * SIMD_WIDTH].chunks(SIMD_WIDTH) {
            assert!(!chunk[0].is_padding(), "a chunk starts with padding");
            let mut bodies = Vec::new();
            for lane in chunk.iter().filter(|r| !r.is_padding()) {
                seen[lane.edge as usize] += 1;
                for id in block[lane.edge as usize].ids {
                    if id != NONE {
                        assert!(!bodies.contains(&id), "body {id} twice in a chunk");
                        bodies.push(id);
                    }
                }
            }
        }
        assert!(seen.iter().all(|&n| n == 1), "a contact is not packed once");
        chunks
    }

    #[test]
    fn complete_blocks_pack_into_the_fewest_chunks() {
        // Between two groups: each of the larger group's sums is a full matching.
        assert_eq!(pack(&block(8, 8, |_, _| true)), 16);
        assert_eq!(pack(&block(8, 9, |_, _| true)), 18);
        assert_eq!(pack(&block(9, 9, |_, _| true)), 21);
        // Inside a group: a matching has at most `n / 2` contacts.
        assert_eq!(pack(&block(8, 0, |_, _| true)), 7);
        assert_eq!(pack(&block(9, 0, |_, _| true)), 9);
    }

    #[test]
    fn partial_blocks_pack_every_contact_once() {
        let mut seed = 3u32;
        let mut keep = move |_: u32, _: u32| {
            seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            seed >> 31 == 0
        };
        let sparse = block(9, 8, &mut keep);
        let chunks = pack(&sparse);
        assert!(
            chunks <= sparse.len().div_ceil(SIMD_WIDTH) + 3,
            "{chunks} chunks"
        );
        pack(&block(9, 0, |a, b| (a + b) % 3 != 0));
        pack(&block(1, 1, |_, _| true));
    }

    #[test]
    fn contacts_with_fixed_bodies_and_busy_bodies_pack() {
        // A body with more than 64 contacts in one block needs a second coloring round.
        let mut busy = block(70, 0, |_, _| true);
        // Contacts with a fixed body (one side `NONE`), several per body.
        for i in 0..20u32 {
            busy.push(Entry {
                r: ContactRef {
                    edge: busy.len() as u32,
                    manifold: 0,
                },
                ids: [i % 5, NONE],
                local: [(i % 5) * 2, NONE],
            });
        }
        let chunks = pack(&busy);
        assert!(chunks >= 70 * 69 / 2 / 35, "{chunks} chunks");
    }
}
