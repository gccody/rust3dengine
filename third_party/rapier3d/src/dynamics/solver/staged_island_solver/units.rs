// Added for Ember: see third_party/README.md.
//! Island units: an alternative contact layout for steps whose awake bodies form many
//! independent islands (piles, debris fields).
//!
//! The color layout solves every color in its own stage, so a pass costs one stage
//! synchronization per color. A dense pile needs hundreds of colors (every body touches
//! hundreds of others), and sixteen such piles side by side need just as many: the passes then
//! spend more time synchronizing and moving body velocities between cores than solving.
//! Bodies of different islands never share a constraint, though, so one worker can solve a
//! whole island through all its colors with no synchronization at all.
//!
//! A *unit* is a set of whole islands (connected through any solver body that is not fixed:
//! dynamic, kinematic or sleeping, so no two units ever write the same solver body). Its
//! chunks are laid out color by color, in the color layout's execution order, and a pass
//! becomes one stage whose work items are units. Every body still meets its constraints in
//! the same order as in the color layout (one per color, colors in execution order) and the
//! SIMD lanes are independent, so both layouts give bit-identical results: the choice between
//! them, made per step from a cost estimate, never changes a simulation.

use crate::alloc_prelude::*;
use core::ops::Range;

use crate::dynamics::solver::manifold_store::ManifoldStore;
use crate::dynamics::solver::solver_contact_graph::ContactRef;
use parry::math::SIMD_WIDTH;

use super::ChunkSegment;

/// The color layout needs at least this many color stages for units to be considered: below,
/// stage synchronization is cheap.
const MIN_COLOR_STAGES: usize = 8;
/// The estimated cost of one stage synchronization, in solved chunks.
pub(super) const STAGE_COST_CHUNKS: usize = 32;
/// Islands are packed into units of at least this many refs (tiny islands would otherwise
/// fill their SIMD lanes alone).
const MIN_UNIT_REFS: usize = 64;
/// Units per worker the packing aims for (stealing evens out the rest).
const UNITS_PER_WORKER: usize = 4;
/// "No island": a ref between two fixed bodies.
const NONE: u32 = u32::MAX;

/// The island-unit layout of a step and its workspaces (kept across steps for their memory).
#[derive(Default)]
pub(super) struct UnitLayout {
    /// The chunk-id range of each unit, in claim order (largest first). Empty when the step
    /// uses the color layout.
    pub(super) units: Vec<Range<usize>>,
    /// The unit layout's single stage (all of `units`), in the shape of the block layout's
    /// stages (see `blocks`).
    pub(super) stages: Vec<Range<usize>>,
    /// The refs in unit-major order; the unit layout's segments point into it.
    refs: Vec<ContactRef>,
    /// The run (color layout segment) of each entry of `refs`.
    runs: Vec<u32>,
    /// Workspace: each ref in execution order with its run and solver bodies (then its island
    /// in place of the first body).
    entries: Vec<(ContactRef, u32, [u32; 2])>,
    /// Workspace: union-find parent of each solver body slot.
    parent: Vec<u32>,
    /// Workspace: refs of each island (indexed by its root slot).
    island_refs: Vec<u32>,
    /// Workspace: unit of each island (indexed by its root slot).
    island_unit: Vec<u32>,
    /// Workspace: refs of each unit, then each unit's start in `refs`.
    unit_refs: Vec<usize>,
    /// Workspace: claim rank of each unit.
    unit_rank: Vec<u32>,
}

fn find(parent: &mut [u32], mut x: u32) -> u32 {
    while parent[x as usize] != x {
        let grandparent = parent[parent[x as usize] as usize];
        parent[x as usize] = grandparent;
        x = grandparent;
    }
    x
}

impl UnitLayout {
    /// Lays the step's contacts out in island units when that is estimated to be cheaper than
    /// the color layout in `segments` (whose parallel stages are `color_ranges`, followed by
    /// the serial tail `tail`, all in execution order). On success, `segments` holds the unit
    /// layout, `self.units` its units, and the new chunk count is returned; otherwise nothing
    /// changes and `self.units` is empty.
    pub(super) fn lay_out(
        &mut self,
        segments: &mut Vec<ChunkSegment>,
        color_ranges: &[(u8, Range<usize>)],
        tail: Range<usize>,
        store: &ManifoldStore,
        num_workers: usize,
    ) -> Option<usize> {
        self.units.clear();
        self.stages.clear();
        if num_workers < 2 || color_ranges.len() < MIN_COLOR_STAGES {
            return None;
        }

        // Every ref in execution order with its run, then its solver bodies: one random read
        // per ref (the manifold), so the reads run on the pool.
        self.entries.clear();
        for (run, segment) in segments.iter().enumerate() {
            self.entries
                .extend(segment.refs().iter().map(|r| (*r, run as u32, [NONE; 2])));
        }
        let fetch = |entry: &mut (ContactRef, u32, [u32; 2])| {
            entry.2 = store.get(entry.0).data.solver_body_ids;
        };
        #[cfg(feature = "parallel")]
        {
            use rayon::prelude::*;
            self.entries
                .par_chunks_mut(4096)
                .for_each(|chunk| chunk.iter_mut().for_each(fetch));
        }
        #[cfg(not(feature = "parallel"))]
        self.entries.iter_mut().for_each(fetch);

        // Islands: union-find over the solver bodies.
        self.parent.clear();
        for &(_, _, [a, b]) in &self.entries {
            for id in [a, b] {
                if id != NONE && id as usize >= self.parent.len() {
                    let from = self.parent.len() as u32;
                    self.parent.extend(from..=id);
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
        let total = self.entries.len();
        self.island_refs.clear();
        self.island_refs.resize(self.parent.len(), 0);
        // Each entry's island replaces its first body.
        for entry in &mut self.entries {
            let [a, b] = entry.2;
            let body = if a != NONE { a } else { b };
            entry.2[0] = if body == NONE {
                NONE
            } else {
                let island = find(&mut self.parent, body);
                self.island_refs[island as usize] += 1;
                island
            };
        }

        // Units: islands at least `target` refs big stand alone; smaller ones are packed, in
        // order of first appearance, into units of about `target` refs.
        let target = (total / (num_workers * UNITS_PER_WORKER)).max(MIN_UNIT_REFS);
        self.island_unit.clear();
        self.island_unit.resize(self.parent.len(), NONE);
        self.unit_refs.clear();
        let mut open: Option<usize> = None;
        for &(_, _, [island, _]) in &self.entries {
            if island == NONE || self.island_unit[island as usize] != NONE {
                continue;
            }
            let size = self.island_refs[island as usize] as usize;
            let unit = if size >= target {
                self.unit_refs.push(0);
                self.unit_refs.len() - 1
            } else {
                match open {
                    Some(u) if self.unit_refs[u] < target => u,
                    _ => {
                        self.unit_refs.push(0);
                        open = Some(self.unit_refs.len() - 1);
                        self.unit_refs.len() - 1
                    }
                }
            };
            self.unit_refs[unit] += size;
            self.island_unit[island as usize] = unit as u32;
        }
        let num_units = self.unit_refs.len();
        if num_units < 2 {
            return None;
        }
        // Refs between fixed bodies (they write no body) join the first unit.
        let none_refs = self.entries.iter().filter(|e| e.2[0] == NONE).count();
        self.unit_refs[0] += none_refs;

        // Claim order: largest units first (stable: ties keep their order).
        let mut order: Vec<u32> = (0..num_units as u32).collect();
        order.sort_by(|a, b| self.unit_refs[*b as usize].cmp(&self.unit_refs[*a as usize]));
        self.unit_rank.clear();
        self.unit_rank.resize(num_units, 0);
        for (rank, unit) in order.iter().enumerate() {
            self.unit_rank[*unit as usize] = rank as u32;
        }
        let unit_of = |island: u32, island_unit: &[u32], unit_rank: &[u32]| -> usize {
            let unit = if island == NONE {
                0
            } else {
                island_unit[island as usize] as usize
            };
            unit_rank[unit] as usize
        };

        // Stable counting sort of the entries by unit rank: within a unit, refs stay in
        // execution order, so runs stay contiguous and in order.
        let mut starts = vec![0usize; num_units + 1];
        for (unit, refs) in self.unit_refs.iter().enumerate() {
            starts[self.unit_rank[unit] as usize + 1] = *refs;
        }
        for i in 0..num_units {
            starts[i + 1] += starts[i];
        }
        let bounds = starts.clone();
        self.refs.clear();
        self.refs.resize(total, ContactRef::PADDING);
        self.runs.clear();
        self.runs.resize(total, 0);
        for &(r, run, [island, _]) in &self.entries {
            let rank = unit_of(island, &self.island_unit, &self.unit_rank);
            let at = starts[rank];
            starts[rank] += 1;
            self.refs[at] = r;
            self.runs[at] = run;
        }

        // The cost of each layout, in solved chunks (stages run their chunks spread over the
        // workers; the serial tail runs on one).
        let stretches = |unit: usize| {
            let (refs, runs) = (bounds[unit]..bounds[unit + 1], &self.runs);
            let mut stretches: Vec<Range<usize>> = Vec::new();
            let mut start = refs.start;
            for i in refs.clone() {
                if runs[i] != runs[start] {
                    stretches.push(start..i);
                    start = i;
                }
            }
            if start < refs.end {
                stretches.push(start..refs.end);
            }
            stretches
        };
        let mut unit_chunks = 0;
        let mut largest = 0;
        for unit in 0..num_units {
            let chunks: usize = stretches(unit)
                .iter()
                .map(|s| s.len().div_ceil(SIMD_WIDTH))
                .sum();
            unit_chunks += chunks;
            largest = largest.max(chunks);
        }
        let color_cost = color_ranges
            .iter()
            .map(|(_, range)| range.len().div_ceil(num_workers))
            .sum::<usize>()
            + tail.len()
            + STAGE_COST_CHUNKS * (color_ranges.len() + 1);
        let unit_cost = largest.max(unit_chunks.div_ceil(num_workers)) + STAGE_COST_CHUNKS;
        if unit_cost >= color_cost {
            return None;
        }

        // The unit layout: per unit, one segment per run.
        segments.clear();
        let mut next_chunk = 0usize;
        for unit in 0..num_units {
            let first = next_chunk;
            for stretch in stretches(unit) {
                let refs = &self.refs[stretch];
                segments.push(ChunkSegment {
                    first_chunk: next_chunk as u32,
                    refs: refs.as_ptr(),
                    len: refs.len() as u32,
                });
                next_chunk += refs.len().div_ceil(SIMD_WIDTH);
            }
            self.units.push(first..next_chunk);
        }
        self.stages.push(0..self.units.len());
        Some(next_chunk)
    }
}
