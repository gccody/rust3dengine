// Modified for Ember: see third_party/README.md.
//! `NarrowPhase::compute_contacts`: the per-step contact-update drivers
//! (single-threaded loop and broadcast parallel-for over the update
//! candidates), plus the deferred solver-graph coloring pass.

use super::pair_update::{
    self, HintsPtr, OUTCOME_CLEARED_IN_GRAPH, OUTCOME_FULL, OUTCOME_FULL_COMPOSITE,
    OUTCOME_RECYCLED_REQUALIFIED, PairTransition,
};
use super::soft_contacts::SoftDetectionCtx;
use super::{
    NarrowPhase, clear_pair_solver_color, collect_pairs_to_update, pack_color_body_info,
    strong_wake_sleeping_side, unpack_color_body_info,
};
use crate::alloc_prelude::*;
use crate::dynamics::{
    ImpulseJointSet, IntegrationParameters, IslandManager, MultibodyJointSet, RigidBodySet,
    SoftBodySet,
};
use crate::geometry::contact_pair::SOLVER_COLOR_UNCOLORED;
use crate::geometry::{ColliderHandle, ColliderSet, ContactPair};
use crate::math::Real;
#[cfg(all(feature = "parallel", feature = "unsync-callbacks"))]
use crate::pipeline::ActiveHooks;
use crate::pipeline::{ActiveEvents, EventHandler, PhysicsHooks};

impl NarrowPhase {
    pub(crate) fn compute_contacts(
        &mut self,
        prediction_distance: Real,
        dt: Real,
        contact_clustering: bool,
        // Contact-recycling drift threshold; `0.0` disables recycling.
        contact_recycle_distance: Real,
        islands: &mut IslandManager,
        bodies: &mut RigidBodySet,
        colliders: &ColliderSet,
        impulse_joints: &ImpulseJointSet,
        multibody_joints: &MultibodyJointSet,
        modified_colliders: &[ColliderHandle],
        hooks: &dyn PhysicsHooks,
        events: &dyn EventHandler,
        // The soft bodies and the step's parameters: the soft contact detection runs on
        // the soft-surface pairs and, after the transitions, on the awake self-colliding
        // meshes (`None`: no soft contact detection, as in the collision pipeline).
        soft_bodies: Option<(&SoftBodySet, &IntegrationParameters)>,
    ) {
        self.update_awake_body_mask(islands);
        let awake_body_mask = core::mem::take(&mut self.awake_body_mask);
        let soft_ctx = soft_bodies.map(|(soft_bodies, params)| SoftDetectionCtx {
            soft_bodies,
            bodies: &*bodies,
            colliders,
            params,
            dt,
        });
        let soft_ctx = soft_ctx.as_ref();

        // The solver hints follow the contact-graph edge indexing; removals are
        // mirrored eagerly, so this resize only matters for appended pairs (their
        // hint is written by the pair-update below) and after a deserialization.
        self.pair_solver_hints
            .resize(self.contact_graph.graph.edges.len(), 0);
        let hints_ptr = HintsPtr(self.pair_solver_hints.as_mut_ptr());
        let hints_ptr = &hints_ptr;

        let query_dispatcher = &*self.query_dispatcher;

        // Edges fully updated this step (bucket membership may have changed) for the
        // incremental maintenance of `solver_contact_graph`; the parallel path
        // collects them through its fold/reduce below.
        #[cfg(not(feature = "parallel"))]
        let mut solver_graph_dirty = {
            let mut d = core::mem::take(&mut self.solver_graph_dirty);
            d.clear();
            d
        };
        // Set when any composite pair (unstable manifold ordinals) was fully
        // updated this step, forcing a from-scratch solver-graph rebuild.
        #[cfg(not(feature = "parallel"))]
        let mut force_full_rebuild = false;

        // Only iterate on pairs involving at least one changed collider instead of
        // the whole graph, which can be very large when most pairs are asleep.
        let mut update_candidates = core::mem::take(&mut self.update_candidates);
        collect_pairs_to_update(
            &mut update_candidates,
            &self.graph_indices,
            &self.contact_graph.graph,
            islands,
            bodies,
            colliders,
            modified_colliders,
            |gid| gid.contact_graph_index,
        );

        // Begin/end-touch transitions detected during the update; applied by the
        // sorted post-loop pass (see `PairTransition`).
        #[cfg(not(feature = "parallel"))]
        let mut transitions: Vec<PairTransition> = Vec::new();
        #[cfg(not(feature = "parallel"))]
        let process_pair = |edge: &mut crate::data::graph::Edge<ContactPair>, edge_id: u32| {
            pair_update::process_pair(
                edge,
                edge_id,
                prediction_distance,
                dt,
                contact_clustering,
                contact_recycle_distance,
                bodies,
                colliders,
                impulse_joints,
                multibody_joints,
                hooks,
                query_dispatcher,
                &awake_body_mask,
                hints_ptr,
                soft_ctx,
                &mut transitions,
            )
        };
        // Takes the hooks as an argument rather than capturing them: under
        // `unsync-callbacks` the workers are handed a `&()` (a no-op `PhysicsHooks` that is
        // `Sync`) and only this thread ever passes the real `hooks`. Then the user hooks
        // are actually applied in another `Sync`-friendly pass.
        #[cfg(feature = "parallel")]
        let process_pair = |edge: &mut crate::data::graph::Edge<ContactPair>,
                            edge_id: u32,
                            hooks: &dyn PhysicsHooks,
                            transitions: &mut Vec<PairTransition>| {
            pair_update::process_pair(
                edge,
                edge_id,
                prediction_distance,
                dt,
                contact_clustering,
                contact_recycle_distance,
                bodies,
                colliders,
                impulse_joints,
                multibody_joints,
                hooks,
                query_dispatcher,
                &awake_body_mask,
                hints_ptr,
                soft_ctx,
                transitions,
            )
        };

        // The pairs are accessed through an index array in an order the hardware
        // prefetcher can't predict; prefetch a few iterations ahead.
        const PREFETCH_AHEAD: usize = 4;

        #[cfg(not(feature = "parallel"))]
        {
            let mut process_pair = process_pair;
            let edges = &mut self.contact_graph.graph.edges;
            for (i, id) in update_candidates.iter().enumerate() {
                if let Some(next_id) = update_candidates.get(i + PREFETCH_AHEAD) {
                    crate::utils::prefetch_read::<2, _>(&edges[*next_id as usize]);
                }
                match process_pair(&mut edges[*id as usize], *id) {
                    OUTCOME_RECYCLED_REQUALIFIED | OUTCOME_FULL => {
                        solver_graph_dirty.push(*id);
                    }
                    OUTCOME_FULL_COMPOSITE | OUTCOME_CLEARED_IN_GRAPH => {
                        solver_graph_dirty.push(*id);
                        force_full_rebuild = true;
                    }
                    _ => {}
                }
            }

            // Canonical order, matching what the parallel path's fold + sort produces.
            // The candidates are gathered per-collider adjacency in the sparse-awake
            // regime, so pushing in visit order is NOT ascending edge id — and this list
            // drives `reconcile_pair` (bucket membership, hence solve order) and the
            // force-event reconciliation, both of which are order-sensitive.
            solver_graph_dirty.sort_unstable();
        }

        #[cfg(not(feature = "parallel"))]
        self.apply_pair_transitions(&mut transitions, islands, bodies, colliders, events);

        #[cfg(feature = "parallel")]
        let mut transitions: Vec<PairTransition> = {
            let edges_ptr = &crate::utils::SyncPtr(self.contact_graph.graph.edges.as_mut_ptr());
            // Stats: (dirty edges, force-full-rebuild — see `OUTCOME_FULL_COMPOSITE`, begin/end-touch
            // transitions). Each worker keeps its own: a shared channel serialized the workers on
            // pile-ups, where every one of hundreds of thousands of new pairs starts touching.
            // Broadcast parallel-for: one broadcast wakes all pool threads at once, then they race
            // a shared cursor for fixed blocks (rayon's split-and-steal ramp-up costs more than the update).
            let process_block = |stats: &mut (Vec<u32>, bool, Vec<PairTransition>),
                                 chunk: &[u32],
                                 hooks: &dyn PhysicsHooks| {
                for (i, id) in chunk.iter().enumerate() {
                    if let Some(next_id) = chunk.get(i + PREFETCH_AHEAD) {
                        crate::utils::prefetch_read::<2, _>(
                            edges_ptr.add(*next_id as usize) as *const _
                        );
                    }
                    // SAFETY: `update_candidates` is deduplicated, so each edge is
                    //         accessed by exactly one iteration.
                    let edge = unsafe { &mut *edges_ptr.add(*id as usize) };
                    match process_pair(edge, *id, hooks, &mut stats.2) {
                        OUTCOME_RECYCLED_REQUALIFIED | OUTCOME_FULL => {
                            stats.0.push(*id);
                        }
                        OUTCOME_FULL_COMPOSITE | OUTCOME_CLEARED_IN_GRAPH => {
                            stats.0.push(*id);
                            stats.1 = true;
                        }
                        _ => {}
                    }
                }
            };

            #[cfg(feature = "unsync-callbacks")]
            let hooked: Vec<u32> = {
                let edges = &self.contact_graph.graph.edges;
                let mut hooked = Vec::new();
                update_candidates.retain(|id| {
                    let pair = &edges[*id as usize].weight;
                    let hooks_of = |h| {
                        colliders
                            .get(h)
                            .map_or(ActiveHooks::empty(), |c| c.active_hooks())
                    };
                    if (hooks_of(pair.collider1) | hooks_of(pair.collider2)).is_empty() {
                        true
                    } else {
                        hooked.push(*id);
                        false
                    }
                });
                hooked
            };

            #[cfg(not(feature = "unsync-callbacks"))]
            let worker_hooks = hooks;
            #[cfg(feature = "unsync-callbacks")]
            let worker_hooks = &();

            // Up to one block's worth of pairs stays on this thread: waking the
            // pool costs more than a few dozen pairs (a single vehicle on a
            // town). Above that, blocks of up to 64 pairs, but at least four
            // per worker: a small step (a few hundred pairs) would otherwise
            // hand all of its pairs to two or three workers.
            const BLOCK: usize = 64;
            const MIN_BLOCK: usize = 8;
            let block = update_candidates
                .len()
                .div_ceil(rayon::current_num_threads().max(1) * 4)
                .clamp(MIN_BLOCK, BLOCK);
            #[allow(unused_mut)]
            let (mut dirty, mut force_full_rebuild, transitions) = if update_candidates.len()
                > BLOCK
            {
                let cursor = core::sync::atomic::AtomicUsize::new(0);
                let candidates = &update_candidates[..];
                let per_thread = rayon::broadcast(|_| {
                    let mut stats = (Vec::new(), false, Vec::new());
                    loop {
                        let start = cursor.fetch_add(block, core::sync::atomic::Ordering::Relaxed);
                        if start >= candidates.len() {
                            break;
                        }
                        let end = (start + block).min(candidates.len());
                        process_block(&mut stats, &candidates[start..end], worker_hooks);
                    }
                    stats
                });
                per_thread
                    .into_iter()
                    .fold((Vec::new(), false, Vec::new()), |mut a, mut b| {
                        a.0.append(&mut b.0);
                        a.1 |= b.1;
                        a.2.append(&mut b.2);
                        a
                    })
            } else {
                let mut stats = (Vec::new(), false, Vec::new());
                process_block(&mut stats, &update_candidates, worker_hooks);
                stats
            };
            #[cfg(feature = "unsync-callbacks")]
            let mut transitions = transitions;
            // The pairs held back above, on this thread: the only place a user hook runs.
            #[cfg(feature = "unsync-callbacks")]
            {
                let mut stats = (dirty, force_full_rebuild, transitions);
                process_block(&mut stats, &hooked, hooks);
                (dirty, force_full_rebuild, transitions) = stats;
                update_candidates.extend_from_slice(&hooked);
            }
            // The reduce order is scheduler-dependent: sort so the fully-updated
            // edge list is deterministic.
            dirty.sort_unstable();
            self.solver_graph_dirty = dirty;
            if force_full_rebuild {
                // A composite pair rebuilt its manifolds: invalidate the graph so
                // the next maintenance pass rebuilds it from scratch.
                self.solver_graph_valid = false;
            }
            transitions
        };

        #[cfg(feature = "parallel")]
        {
            // The workers' lists come in a scheduler-dependent order: the apply pass sorts
            // them (it mutates persistent island and coloring state whose layout must not
            // depend on the schedule).
            self.apply_pair_transitions(&mut transitions, islands, bodies, colliders, events);
        }

        // The self contacts, once the transitions woke the bodies a new pair touches (the context
        // is rebuilt: the transitions borrowed the bodies mutably).
        if let Some((soft_bodies, params)) = soft_bodies {
            let ctx = SoftDetectionCtx {
                soft_bodies,
                bodies: &*bodies,
                colliders,
                params,
                dt,
            };
            self.update_soft_self_contacts(&ctx, bodies);
        }

        self.update_candidates = update_candidates;
        self.awake_body_mask = awake_body_mask;
        #[cfg(not(feature = "parallel"))]
        {
            self.solver_graph_dirty = solver_graph_dirty;
            if force_full_rebuild {
                // A composite pair rebuilt its manifolds: invalidate the graph so
                // the next maintenance pass rebuilds it from scratch (see
                // `OUTCOME_FULL_COMPOSITE`).
                self.solver_graph_valid = false;
            }
        }
    }

    /// Applies the begin/end-touch transitions recorded by the pair update, in
    /// sorted edge-id order: event emission, sleeping-side wake-up, solver
    /// coloring, and persistent-island link/unlink. The sort makes the resulting
    /// island and coloring state independent of the update schedule (parallel
    /// completion order or serial iteration order).
    fn apply_pair_transitions(
        &mut self,
        transitions: &mut [PairTransition],
        islands: &mut IslandManager,
        bodies: &mut RigidBodySet,
        colliders: &ColliderSet,
        events: &dyn EventHandler,
    ) {
        // Each edge changes touching state at most once per update: the ids are distinct,
        // so the parallel sort gives the same order.
        par_sort_unstable_by_key(transitions, |&(edge_id, ..)| edge_id);

        let mut color_todo = core::mem::take(&mut self.solver_color_todo);
        color_todo.clear();
        for &(edge_id, parent1, parent2, any_active_contact) in transitions.iter() {
            // Whether a begin-touch pair takes a color (see `apply_deferred_solver_coloring`).
            let color_state;
            {
                let pair = &mut self.contact_graph.graph.edges[edge_id as usize].weight;
                color_state = match pair.rigid() {
                    Some(rigid) if rigid.solver_color == SOLVER_COLOR_UNCOLORED => 0,
                    _ => NO_COLOR,
                };
                let co1 = &colliders[pair.collider1];
                let co2 = &colliders[pair.collider2];
                let active_events = co1.flags.active_events | co2.flags.active_events;
                if active_events.contains(ActiveEvents::COLLISION_EVENTS) {
                    if any_active_contact {
                        pair.emit_start_event(bodies, colliders, events);
                    } else {
                        pair.emit_stop_event(bodies, colliders, events);
                    }
                }
                // Persistent solver-graph color: begin-touch coloring is deferred to
                // the sorted coloring pass (order-insensitive greedy); end-touch frees
                // its color first so that pass sees it.
                if !any_active_contact {
                    clear_pair_solver_color(&mut self.body_solver_color_masks, pair);
                }
            }

            // Wake rule (whole-island sleep): starts wake unconditionally; stops
            // never wake (touching implies same island, so a moving support means the
            // island is already awake — support loss can't strand a sleeping body).
            if any_active_contact {
                strong_wake_sleeping_side(islands, bodies, parent1, parent2);
                let body_info = |h: Option<crate::dynamics::RigidBodyHandle>| {
                    h.map(|h| {
                        let rb = &bodies[h];
                        (h.into_raw_parts().0, rb.is_fixed())
                    })
                };
                color_todo.push([
                    edge_id,
                    pack_color_body_info(body_info(parent1)),
                    pack_color_body_info(body_info(parent2)),
                    color_state,
                ]);
            }

            islands.interaction_changed(bodies, parent1, parent2, any_active_contact);
            // Persistent islands: a touching transition links/unlinks the
            // pair's contact edge (link merges the two islands).
            if any_active_contact {
                islands
                    .persistent
                    .link_contact(bodies, edge_id, parent1, parent2);
            } else {
                islands.persistent.unlink_contact(edge_id);
            }
        }
        self.apply_deferred_solver_coloring(&mut color_todo);
        self.solver_color_todo = color_todo;
    }

    /// Greedily colors `color_todo` entries (`[edge id, packed body infos, color]`, see
    /// [`pack_color_body_info`]; the color is [`NO_COLOR`] for a pair that takes none) after
    /// sorting into canonical `(min, max body id)` order, making the coloring discovery-order
    /// independent (first-fit packs ≈ Δ colors, not ≈ 2Δ).
    ///
    /// Ember: the pairs are read and written in edge order, apart from the coloring itself,
    /// which only needs the bodies' color masks: a pile-up colors ~125,000 new pairs in one
    /// step, and reading and writing each pair in body order cost a cache miss each. The
    /// transitions loop notes which pairs take a color (it reads each pair anyway), the
    /// colors are picked in body order (sorted by counting), then written in edge order on
    /// the thread pool. The colors are the same as when each pair is colored in place.
    fn apply_deferred_solver_coloring(&mut self, color_todo: &mut [[u32; 4]]) {
        // The coloring order: by `(min, max body id, edge id)`, as positions in `color_todo`.
        let mut order = core::mem::take(&mut self.solver_color_order);
        body_pair_order(color_todo, &mut order, &mut self.solver_color_counts);
        let masks = &mut self.body_solver_color_masks;
        for &at in &order {
            let entry = &mut color_todo[at as usize];
            if entry[3] != NO_COLOR {
                let (color, [a, b]) = super::pick_pair_solver_color(
                    masks,
                    unpack_color_body_info(entry[1]),
                    unpack_color_body_info(entry[2]),
                );
                // The body infos are spent: the entry keeps the bodies holding the color.
                *entry = [entry[0], a, b, color as u32];
            }
        }
        self.solver_color_order = order;

        // Each pair takes its color, in edge order.
        let edges = &mut self.contact_graph.graph.edges;
        let write = |pair: &mut ContactPair, &[_, a, b, color]: &[u32; 4]| {
            if color != NO_COLOR {
                if let Some(pair) = pair.rigid_mut() {
                    pair.solver_color = color as u8;
                    pair.solver_color_bodies = [a, b];
                }
            }
        };
        #[cfg(feature = "parallel")]
        if color_todo.len() >= 4096 {
            use rayon::prelude::*;
            // Runs of entries with the slice of edges from their first edge on (the entries
            // are in edge order and their edges distinct, so the slices are disjoint).
            let mut jobs = Vec::with_capacity(color_todo.len().div_ceil(1024));
            let (mut rest, mut base) = (&mut edges[..], 0usize);
            for run in color_todo.chunks(1024) {
                let first = run[0][0] as usize;
                let (_, from_first) = core::mem::take(&mut rest).split_at_mut(first - base);
                let len = run[run.len() - 1][0] as usize + 1 - first;
                let (slice, after) = from_first.split_at_mut(len);
                jobs.push((run, slice, first));
                rest = after;
                base = first + len;
            }
            jobs.into_par_iter().for_each(|(run, slice, first)| {
                for entry in run {
                    write(&mut slice[entry[0] as usize - first].weight, entry);
                }
            });
            return;
        }
        for entry in color_todo.iter() {
            write(&mut edges[entry[0] as usize].weight, entry);
        }
    }
}

/// Ember: the color of a `NarrowPhase::solver_color_todo` entry whose pair takes none (a
/// soft pair, or one already colored).
const NO_COLOR: u32 = u32::MAX;

/// Ember: fills `order` with the positions of `todo`'s entries (`[edge id, packed body
/// infos, _]`, in edge order) sorted by `(min, max body id, edge id)` (no body sorts last).
/// Many entries (a pile-up's ~125,000 begin-touch pairs) are sorted by counting, twice
/// (stable, so the edge order stays within a body pair); few are sorted by comparison.
/// `counts` is a workspace.
fn body_pair_order(todo: &[[u32; 4]], order: &mut Vec<u32>, counts: &mut Vec<u32>) {
    let id = |i: u32| if i == u32::MAX { u32::MAX } else { i >> 1 };
    let pair = |e: &[u32; 4]| {
        let (a, b) = (id(e[1]), id(e[2]));
        (a.min(b), a.max(b))
    };
    order.clear();
    order.extend(0..todo.len() as u32);
    let num_ids = todo
        .iter()
        .flat_map(|e| [id(e[1]), id(e[2])])
        .filter(|&i| i != u32::MAX)
        .max()
        .map_or(0, |i| i as usize + 1);
    if todo.len() < 4096 || num_ids > todo.len() {
        par_sort_unstable_by_key(order, |&at| {
            let e = &todo[at as usize];
            (pair(e), e[0])
        });
        return;
    }
    // Bucket `num_ids` holds "no body".
    let bucket = |i: u32| (i as usize).min(num_ids);
    let mut scratch = Vec::with_capacity(todo.len());
    for digit in [1, 0] {
        counts.clear();
        counts.resize(num_ids + 2, 0);
        for &at in order.iter() {
            let (lo, hi) = pair(&todo[at as usize]);
            counts[bucket(if digit == 0 { lo } else { hi }) + 1] += 1;
        }
        for i in 0..=num_ids {
            counts[i + 1] += counts[i];
        }
        scratch.clear();
        scratch.resize(todo.len(), 0);
        for &at in order.iter() {
            let (lo, hi) = pair(&todo[at as usize]);
            let slot = &mut counts[bucket(if digit == 0 { lo } else { hi })];
            scratch[*slot as usize] = at;
            *slot += 1;
        }
        core::mem::swap(order, &mut scratch);
    }
}

/// Ember: sorts `items` by a key no two items share, on the thread pool when there are
/// many (a pile-up begins ~125,000 contacts in one step): with distinct keys any sort gives
/// the same order.
fn par_sort_unstable_by_key<T: Send, K: Ord>(items: &mut [T], key: impl Fn(&T) -> K + Sync) {
    #[cfg(feature = "parallel")]
    if items.len() >= 4096 {
        use rayon::prelude::*;
        items.par_sort_unstable_by_key(key);
        return;
    }
    items.sort_unstable_by_key(key);
}
