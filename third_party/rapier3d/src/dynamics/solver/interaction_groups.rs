// Modified for Ember: see third_party/README.md.
use crate::alloc_prelude::*;
use crate::dynamics::JointGraphEdge;
use crate::dynamics::solver::manifold_store::ManifoldStore;
use crate::dynamics::solver::solver_contact_graph::ContactRef;

use crate::dynamics::RigidBodyHandle;

pub(crate) struct ParallelInteractionGroups {
    bodies_color: Vec<u128>,         // Workspace.
    interaction_indices: Vec<usize>, // Workspace.
    interaction_colors: Vec<usize>,  // Workspace.
    sorted_interactions: Vec<usize>,
    groups: Vec<usize>,
    group_colors: Vec<u8>,
}

impl ParallelInteractionGroups {
    pub fn new() -> Self {
        Self {
            bodies_color: Vec::new(),
            interaction_indices: Vec::new(),
            interaction_colors: Vec::new(),
            sorted_interactions: Vec::new(),
            groups: Vec::new(),
            group_colors: Vec::new(),
        }
    }

    pub fn group(&self, i: usize) -> &[usize] {
        let range = self.groups[i]..self.groups[i + 1];
        &self.sorted_interactions[range]
    }

    /// The color id assigned to the `i`-th group.
    pub fn group_color(&self, i: usize) -> u8 {
        self.group_colors[i]
    }

    pub fn num_groups(&self) -> usize {
        self.groups.len().saturating_sub(1)
    }

    /// Greedy per-color grouping over the joints' stamped solver-body ids (`solver_body_ids`:
    /// `active_set_id` per side, or `u32::MAX` for a world-attached side — fixed, sleeping, or
    /// no body). Never dereferences the rigid-body set. NOTE: multibody-linked interactions
    /// must not be passed here (categorization routes them to the serial generic path): the
    /// coloring would need to remap a multibody's links to one representative body to keep
    /// same-color interactions truly independent.
    #[inline]
    fn keep_or_pick(stored: u8, color_mask: u128, pick: impl FnOnce() -> usize) -> usize {
        if stored < 128 && color_mask & (1u128 << stored) == 0 {
            return stored as usize;
        }
        pick()
    }

    pub fn group_interactions(
        &mut self,
        num_island_bodies: usize,
        interactions: &mut [JointGraphEdge],
        interaction_indices: &[usize],
        // Per-body masks (indexed by rigid-body arena index) of colors already used by another
        // constraint kind (e.g. the contacts' persistent solver colors): colors assigned here
        // avoid them, so same-id groups of both colorings never share a body. Empty = disabled.
        external_color_masks: &[u128],
    ) {
        self.bodies_color.clear();
        self.interaction_indices.clear();
        self.groups.clear();
        self.sorted_interactions.clear();
        self.interaction_colors.clear();
        self.group_colors.clear();

        let external_mask = |handle: RigidBodyHandle| {
            external_color_masks
                .get(handle.into_raw_parts().0 as usize)
                .copied()
                .unwrap_or(0)
        };

        // Color 128 is the "couldn't color" overflow bucket (used when a body's
        // 128-bit color mask is exhausted); consumers must solve it serially.
        let mut color_len = [0; 129];
        self.bodies_color.resize(num_island_bodies, 0u128);
        self.interaction_indices
            .extend_from_slice(interaction_indices);
        self.interaction_colors.resize(interaction_indices.len(), 0);
        let bcolors = &mut self.bodies_color;

        for (interaction_id, color) in self
            .interaction_indices
            .iter()
            .zip(self.interaction_colors.iter_mut())
        {
            // Solver-body ids stamped by the selection pass; `u32::MAX` is a
            // world-attached side (fixed, sleeping, or no body): it doesn't
            // conflict with anything.
            let joint = &interactions[*interaction_id].weight;
            let stored_color = joint.solver_color;
            let [id1, id2] = joint.solver_body_ids;
            let is_fixed1 = id1 == u32::MAX;
            let is_fixed2 = id2 == u32::MAX;
            // Colors used by the external coloring on the pair's bodies (indexed
            // by rigid-body arena index — no arena read); the color chosen below
            // must avoid them.
            let ext_mask = external_mask(joint.body1) | external_mask(joint.body2);

            // Grow the masks to cover appended (frontier) solver-body slots.
            let max_id = if is_fixed1 { 0 } else { id1 as usize }.max(if is_fixed2 {
                0
            } else {
                id2 as usize
            });
            if max_id >= bcolors.len() {
                bcolors.resize(max_id + 1, 0u128);
            }

            match (is_fixed1, is_fixed2) {
                (false, false) => {
                    // Reserve the top colors for dynamic-vs-fixed contacts so those are solved
                    // last (see `SOLVER_DYNAMIC_COLOR_COUNT`); dyn-vs-dyn overflows instead of
                    // encroaching on that band.
                    let color_mask = bcolors[id1 as usize] | bcolors[id2 as usize] | ext_mask;
                    let dynamic_free =
                        !color_mask & ((1u128 << crate::geometry::SOLVER_DYNAMIC_COLOR_COUNT) - 1);
                    *color = Self::keep_or_pick(stored_color, color_mask, || {
                        dynamic_free.trailing_zeros() as usize
                    });
                    color_len[*color] += 1;
                    if *color < 128 {
                        bcolors[id1 as usize] |= 1 << *color;
                        bcolors[id2 as usize] |= 1 << *color;
                    }
                }
                (true, false) | (false, true) => {
                    let id = if is_fixed1 { id2 } else { id1 } as usize;
                    let color_mask = bcolors[id] | ext_mask;
                    let free = !color_mask;
                    *color = Self::keep_or_pick(stored_color, color_mask, || {
                        if free == 0 {
                            128
                        } else {
                            127 - free.leading_zeros() as usize
                        }
                    });
                    color_len[*color] += 1;
                    if *color < 128 {
                        bcolors[id] |= 1 << *color;
                    }
                }
                (true, true) => unreachable!(),
            }
        }

        // Persist the assignment: the next rebuild starts from these colors, so a cold
        // assembly reproduces the layout a warm one is holding.
        for (interaction_id, color) in self
            .interaction_indices
            .iter()
            .zip(self.interaction_colors.iter())
        {
            interactions[*interaction_id].weight.solver_color = *color as u8;
        }

        let mut sort_offsets = [0; 129];
        let mut last_offset = 0;

        for i in 0..129 {
            if color_len[i] != 0 {
                self.groups.push(last_offset);
                self.group_colors.push(i as u8);
                sort_offsets[i] = last_offset;
                last_offset += color_len[i];
            }
        }

        self.sorted_interactions
            .resize(interaction_indices.len(), 0);

        for (interaction_id, color) in interaction_indices
            .iter()
            .zip(self.interaction_colors.iter())
        {
            self.sorted_interactions[sort_offsets[*color]] = *interaction_id;
            sort_offsets[*color] += 1;
        }

        self.groups.push(self.sorted_interactions.len());
    }
}

pub(crate) struct InteractionGroups {
    /// Per solver body, the colors of the current round it already takes part in.
    body_masks: Vec<u128>,
    /// Workspaces of [`Self::color_manifold_refs`]: the refs still to color (with their solver
    /// body ids), the ones a round could not color, and each colored ref's color.
    color_pending: Vec<(ContactRef, u32, u32)>,
    color_next: Vec<(ContactRef, u32, u32)>,
    color_of: Vec<u8>,
}

impl InteractionGroups {
    pub fn new() -> Self {
        Self {
            body_masks: Vec::new(),
            color_pending: Vec::new(),
            color_next: Vec::new(),
            color_of: Vec::new(),
        }
    }

    /// Colors the overflow-color manifolds (which may share bodies) into body-disjoint colors
    /// with no limit on their number, so the solver can run each color in parallel instead of
    /// solving the whole overflow serially. A dense pile (hundreds of bodies all touching each
    /// other) needs far more than the persistent graph's 128 colors: before this, most of its
    /// contacts landed in the serial overflow tail.
    ///
    /// Greedy first-fit in rounds of 128 colors (the `u128` body masks): a ref that conflicts
    /// with all 128 colors of a round waits for the next round. Appends the colored refs to `out`
    /// color by color and pushes each color's `(start, len)` range of `out` to `runs`. Refs the
    /// solver skips (both sides fixed, no active contact) are dropped. Deterministic: depends only on the order of `refs`.
    pub fn color_manifold_refs(
        &mut self,
        num_island_bodies: usize,
        store: &ManifoldStore,
        refs: &[ContactRef],
        out: &mut Vec<ContactRef>,
        runs: &mut Vec<(u32, u32)>,
    ) {
        self.color_pending.clear();
        let mut max_id = 0usize;
        for r in refs {
            let data = &store.get(*r).data;
            let [id1, id2] = data.solver_body_ids;
            if (id1 == u32::MAX && id2 == u32::MAX) || data.num_active_contacts() == 0 {
                continue;
            }
            if id1 != u32::MAX {
                max_id = max_id.max(id1 as usize);
            }
            if id2 != u32::MAX {
                max_id = max_id.max(id2 as usize);
            }
            self.color_pending.push((*r, id1, id2));
        }
        if self.color_pending.is_empty() {
            return;
        }
        let num_bodies = num_island_bodies.max(max_id + 1);
        if self.body_masks.len() < num_bodies {
            self.body_masks.resize(num_bodies, 0u128);
        }

        while !self.color_pending.is_empty() {
            self.color_next.clear();
            self.color_of.clear();
            let mut color_len = [0u32; 128];
            // NOTE: fixed bodies don't transmit forces, so they imply no conflicts.
            let mask = |masks: &[u128], id: u32| {
                if id == u32::MAX {
                    0
                } else {
                    masks[id as usize]
                }
            };
            for &(r, id1, id2) in &self.color_pending {
                let free = !(mask(&self.body_masks, id1) | mask(&self.body_masks, id2));
                if free == 0 {
                    self.color_next.push((r, id1, id2));
                    self.color_of.push(u8::MAX);
                    continue;
                }
                let color = free.trailing_zeros();
                let bit = 1u128 << color;
                for id in [id1, id2] {
                    if id != u32::MAX {
                        self.body_masks[id as usize] |= bit;
                    }
                }
                color_len[color as usize] += 1;
                self.color_of.push(color as u8);
            }

            // Counting sort of this round's colored refs into `out`.
            let base = out.len();
            let mut offsets = [0usize; 128];
            let mut at = base;
            for (color, len) in color_len.iter().enumerate() {
                offsets[color] = at;
                if *len != 0 {
                    runs.push((at as u32, *len));
                }
                at += *len as usize;
            }
            out.resize(at, ContactRef::PADDING);
            for (&(r, _, _), &color) in self.color_pending.iter().zip(&self.color_of) {
                if color != u8::MAX {
                    out[offsets[color as usize]] = r;
                    offsets[color as usize] += 1;
                }
            }

            for &(_, id1, id2) in &self.color_pending {
                for id in [id1, id2] {
                    if id != u32::MAX {
                        self.body_masks[id as usize] = 0;
                    }
                }
            }
            core::mem::swap(&mut self.color_pending, &mut self.color_next);
        }
    }
}
