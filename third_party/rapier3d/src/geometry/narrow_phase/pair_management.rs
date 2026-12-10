// Modified for Ember: see third_party/README.md.
//! Contact/intersection pair lifecycle: collider removal, user-change handling,
//! pair insertion/removal in the interaction graphs (with persistent
//! solver-structure mirroring), and broad-phase event registration.

use super::{
    ColliderGraphIndices, NarrowPhase, PairRemovalMode, assign_pair_solver_color,
    clear_pair_solver_color,
};
use crate::alloc_prelude::*;
use crate::data::graph::{EdgeIndex, NodeIndex};
use crate::dynamics::solver::solver_contact_graph::GraphPos;
use crate::dynamics::{IslandManager, RigidBodySet};
use crate::geometry::contact_pair::{SOLVER_COLOR_OVERFLOW, SOLVER_COLOR_UNCOLORED};
use crate::geometry::{
    BroadPhasePairEvent, ColliderChanges, ColliderGraphIndex, ColliderHandle, ColliderPair,
    ColliderSet, CollisionEvent, ContactManifoldData, ContactPair, InteractionGraph,
    IntersectionPair, PairEventStatus,
};
use crate::pipeline::{ActiveEvents, EventHandler};
use crate::prelude::CollisionEventFlags;
use parry::utils::hashmap::{Entry, HashMap};

impl NarrowPhase {
    /// Maintain the narrow-phase internal state by taking collider removal into account.
    #[profiling::function]
    pub fn handle_user_changes(
        &mut self,
        mut islands: Option<&mut IslandManager>,
        modified_colliders: &[ColliderHandle],
        removed_colliders: &[ColliderHandle],
        colliders: &mut ColliderSet,
        bodies: &mut RigidBodySet,
        events: &dyn EventHandler,
    ) {
        // TODO: avoid these hash-maps.
        // They are necessary to handle the swap-remove done internally
        // by the contact/intersection graphs when a node is removed.
        let mut prox_id_remap = HashMap::default();
        let mut contact_id_remap = HashMap::default();

        for collider in removed_colliders {
            // NOTE: if the collider does not have any graph indices currently, there is nothing
            // to remove in the narrow-phase for this collider.
            if let Some(graph_idx) = self
                .graph_indices
                .remove(collider.0, ColliderGraphIndices::invalid())
            {
                let intersection_graph_id = prox_id_remap
                    .get(collider)
                    .copied()
                    .unwrap_or(graph_idx.intersection_graph_index);
                let contact_graph_id = contact_id_remap
                    .get(collider)
                    .copied()
                    .unwrap_or(graph_idx.contact_graph_index);

                self.remove_collider(
                    intersection_graph_id,
                    contact_graph_id,
                    islands.as_deref_mut(),
                    colliders,
                    bodies,
                    &mut prox_id_remap,
                    &mut contact_id_remap,
                    events,
                );
            }
        }

        self.handle_user_changes_on_colliders(
            islands,
            modified_colliders,
            colliders,
            bodies,
            events,
        );
    }

    #[profiling::function]
    pub(crate) fn remove_collider(
        &mut self,
        intersection_graph_id: ColliderGraphIndex,
        contact_graph_id: ColliderGraphIndex,
        mut islands: Option<&mut IslandManager>,
        colliders: &mut ColliderSet,
        bodies: &mut RigidBodySet,
        prox_id_remap: &mut HashMap<ColliderHandle, ColliderGraphIndex>,
        contact_id_remap: &mut HashMap<ColliderHandle, ColliderGraphIndex>,
        events: &dyn EventHandler,
    ) {
        // Wake up every body in contact with the deleted collider and generate Stopped collision events.
        if let Some(islands) = islands.as_deref_mut() {
            for (a, b, pair) in self.contact_graph.interactions_with(contact_graph_id) {
                if let Some(parent) = colliders.get(a).and_then(|c| c.parent.as_ref()) {
                    islands.wake_up(bodies, parent.handle, true)
                }

                if let Some(parent) = colliders.get(b).and_then(|c| c.parent.as_ref()) {
                    islands.wake_up(bodies, parent.handle, true)
                }

                if pair
                    .event_status
                    .contains(PairEventStatus::START_EVENT_EMITTED)
                {
                    events.handle_collision_event(
                        bodies,
                        colliders,
                        CollisionEvent::Stopped(a, b, CollisionEventFlags::REMOVED),
                        Some(pair),
                    );
                }
            }
        } else {
            // If there is no island, don’t wake-up bodies, but do send the Stopped collision event.
            for (a, b, pair) in self.contact_graph.interactions_with(contact_graph_id) {
                if pair
                    .event_status
                    .contains(PairEventStatus::START_EVENT_EMITTED)
                {
                    events.handle_collision_event(
                        bodies,
                        colliders,
                        CollisionEvent::Stopped(a, b, CollisionEventFlags::REMOVED),
                        Some(pair),
                    );
                }
            }
        }

        // Generate Stopped collision events for intersections.
        for (a, b, pair) in self
            .intersection_graph
            .interactions_with(intersection_graph_id)
        {
            if pair.start_event_emitted {
                events.handle_collision_event(
                    bodies,
                    colliders,
                    CollisionEvent::Stopped(
                        a,
                        b,
                        CollisionEventFlags::REMOVED | CollisionEventFlags::SENSOR,
                    ),
                    None,
                );
            }
        }

        // We have to manage the fact that one other collider will
        // have its graph index changed because of the node's swap-remove.
        if let Some(replacement) = self.intersection_graph.remove_node(intersection_graph_id) {
            if let Some(replacement) = self.graph_indices.get_mut(replacement.0) {
                replacement.intersection_graph_index = intersection_graph_id;
            } else {
                prox_id_remap.insert(replacement, intersection_graph_id);
                // I feel like this should never happen now that the narrow-phase is the one owning
                // the graph_indices. Let's put an unreachable in there and see if anybody still manages
                // to reach it. If nobody does, we will remove this.
                unreachable!();
            }
        }

        // Node removal swap-removes contact-graph edges, shifting the edge indices the
        // solver graph's `ContactRef`s and the force-event list are keyed by (neither is
        // mirrored through node removal), so both must be rebuilt from scratch next step.
        self.solver_graph_valid = false;
        self.force_list_valid = false;
        let pair_solver_hints = &mut self.pair_solver_hints;
        // Persistent islands can't be rebuilt lazily like the tables above:
        // unlink each removed edge and mirror each swap-remove exactly.
        let mut edges_len = self.contact_graph.graph.edges.len();
        let mut pi = islands.map(|i| &mut i.persistent);
        if let Some(replacement) = self
            .contact_graph
            .remove_node_with(contact_graph_id, &mut |e| {
                // Mirror the edges vec's swap_remove on the solver hints (on length
                // mismatch — deserialized state — drop them; they rebuild lazily).
                if e.index() < pair_solver_hints.len() {
                    pair_solver_hints.swap_remove(e.index());
                } else {
                    pair_solver_hints.clear();
                }

                edges_len -= 1;
                if let Some(pi) = pi.as_deref_mut() {
                    pi.unlink_contact(e.index() as u32);
                    pi.contact_edge_removed(e.index() as u32, edges_len as u32);
                }
            })
        {
            if let Some(replacement) = self.graph_indices.get_mut(replacement.0) {
                replacement.contact_graph_index = contact_graph_id;
            } else {
                contact_id_remap.insert(replacement, contact_graph_id);
                // I feel like this should never happen now that the narrow-phase is the one owning
                // the graph_indices. Let's put an unreachable in there and see if anybody still manages
                // to reach it. If nobody does, we will remove this.
                unreachable!();
            }
        }
    }

    #[profiling::function]
    pub(crate) fn handle_user_changes_on_colliders(
        &mut self,
        mut islands: Option<&mut IslandManager>,
        modified_colliders: &[ColliderHandle],
        colliders: &ColliderSet,
        bodies: &mut RigidBodySet,
        events: &dyn EventHandler,
    ) {
        let mut pairs_to_remove = vec![];

        for handle in modified_colliders {
            // NOTE: we use `get` because the collider may no longer
            //       exist if it has been removed.
            if let Some(co) = colliders.get(*handle) {
                // Any user modification can flip the contact-force-event config
                // (`ActiveEvents`/threshold have no change flag), so flag its pairs for
                // force-event membership reconciliation at the next graph maintenance.
                if let Some(gid) = self.graph_indices.get(handle.0) {
                    if InteractionGraph::<ColliderHandle, ContactPair>::is_graph_index_valid(
                        gid.contact_graph_index,
                    ) {
                        for edge in self.contact_graph.graph.edges(gid.contact_graph_index) {
                            self.force_event_flagged.push(edge.id().index() as u32);
                        }
                    }
                }

                if !co.changes.needs_narrow_phase_update() {
                    // No flag relevant to the narrow-phase is enabled for this collider.
                    continue;
                }

                if let Some(gid) = self.graph_indices.get(handle.0) {
                    // For each modified colliders, we need to wake-up the bodies it is in contact with
                    // so that the narrow-phase properly takes into account the change in, e.g.,
                    // collision groups. Waking up the modified collider's parent isn't enough because
                    // it could be a fixed or kinematic body which don't propagate the wake-up state.
                    // A pure in-place deformation (soft-body surface) is simulation-driven, not a
                    // user change: it must not keep its island awake.
                    let deformed_only = (co.changes
                        & !(ColliderChanges::IN_MODIFIED_SET | ColliderChanges::DEFORMED))
                        .is_empty();
                    if let Some(islands) = islands.as_deref_mut().filter(|_| !deformed_only) {
                        if let Some(co_parent) = &co.parent {
                            islands.wake_up(bodies, co_parent.handle, true);
                        }

                        for inter in self
                            .contact_graph
                            .interactions_with(gid.contact_graph_index)
                        {
                            let other_handle = if *handle == inter.0 { inter.1 } else { inter.0 };
                            let other_parent = colliders
                                .get(other_handle)
                                .and_then(|co| co.parent.as_ref());

                            if let Some(other_parent) = other_parent {
                                islands.wake_up(bodies, other_parent.handle, true);
                            }
                        }
                    }

                    // A parent or effective-dominance change (re-parenting, body type
                    // change) invalidates the solver graph colors of this collider's
                    // pairs: release and re-assign them with the current bodies.
                    if co.changes.intersects(
                        ColliderChanges::PARENT | ColliderChanges::PARENT_EFFECTIVE_DOMINANCE,
                    ) {
                        let mut edges_to_recolor = alloc::vec::Vec::new();
                        for edge in self.contact_graph.graph.edges(gid.contact_graph_index) {
                            edges_to_recolor.push(edge.id().index());
                        }

                        for edge_id in edges_to_recolor {
                            let pair = &mut self.contact_graph.graph.edges[edge_id].weight;
                            clear_pair_solver_color(&mut self.body_solver_color_masks, pair);

                            let touching = pair.has_any_active_contact();
                            if touching {
                                let body_info = |co: ColliderHandle| {
                                    colliders
                                        .get(co)
                                        .and_then(|co| co.parent.as_ref())
                                        .map(|p| {
                                            let rb = &bodies[p.handle];
                                            (p.handle.into_raw_parts().0, rb.is_fixed())
                                        })
                                };
                                let info1 = body_info(pair.collider1);
                                let info2 = body_info(pair.collider2);
                                assign_pair_solver_color(
                                    &mut self.body_solver_color_masks,
                                    pair,
                                    info1,
                                    info2,
                                );
                            }

                            // Persistent islands: after re-parenting or a body type change,
                            // a link recorded with the old endpoints may no longer describe
                            // connectivity (a link to a fixed body doesn't connect). Update it.
                            if let Some(islands) = islands.as_deref_mut() {
                                let parent = |co: ColliderHandle| {
                                    colliders.get(co).and_then(|c| c.parent.map(|p| p.handle))
                                };
                                let pair = &self.contact_graph.graph.edges[edge_id].weight;
                                let (co1, co2) = (pair.collider1, pair.collider2);
                                islands.persistent.unlink_contact(edge_id as u32);
                                if touching {
                                    islands.persistent.link_contact(
                                        bodies,
                                        edge_id as u32,
                                        parent(co1),
                                        parent(co2),
                                    );
                                }
                            }
                        }
                    }

                    // For each collider which had their sensor status modified, we need
                    // to transfer their contact/intersection graph edges to the intersection/contact graph.
                    // To achieve this we will remove the relevant contact/intersection pairs form the
                    // contact/intersection graphs, and then add them into the other graph.
                    if co.changes.intersects(ColliderChanges::TYPE) {
                        if co.is_sensor() {
                            // Find the contact pairs for this collider and
                            // push them to `pairs_to_remove`.
                            for inter in self
                                .contact_graph
                                .interactions_with(gid.contact_graph_index)
                            {
                                pairs_to_remove.push((
                                    ColliderPair::new(inter.0, inter.1),
                                    PairRemovalMode::FromContactGraph,
                                ));
                            }
                        } else {
                            // Find the contact pairs for this collider and
                            // push them to `pairs_to_remove` if both involved
                            // colliders are not sensors.
                            for inter in self
                                .intersection_graph
                                .interactions_with(gid.intersection_graph_index)
                                .filter(|(h1, h2, _)| {
                                    !colliders[*h1].is_sensor() && !colliders[*h2].is_sensor()
                                })
                            {
                                pairs_to_remove.push((
                                    ColliderPair::new(inter.0, inter.1),
                                    PairRemovalMode::FromIntersectionGraph,
                                ));
                            }
                        }
                    }

                    // NOTE: if a collider only changed parent, we don’t need to remove it from any
                    //       of the graphs as re-parenting doesn’t change the sensor status of a
                    //       collider. If needed, their collision/intersection data will be
                    //       updated/removed automatically in the contact or intersection update
                    //       functions.
                }
            }
        }

        // Remove the pair from the relevant graph.
        for pair in &pairs_to_remove {
            self.remove_pair(
                islands.as_deref_mut(),
                colliders,
                bodies,
                &pair.0,
                events,
                pair.1,
                None,
            );
        }

        // Add the removed pair to the relevant graph.
        for pair in pairs_to_remove {
            self.add_pair(colliders, &pair.0, None);
        }
    }

    #[profiling::function]
    fn remove_pair(
        &mut self,
        mut islands: Option<&mut IslandManager>,
        colliders: &ColliderSet,
        bodies: &mut RigidBodySet,
        pair: &ColliderPair,
        events: &dyn EventHandler,
        mode: PairRemovalMode,
        mut batch: Option<&mut PairBatch>,
    ) {
        if let (Some(co1), Some(co2)) =
            (colliders.get(pair.collider1), colliders.get(pair.collider2))
        {
            // TODO: could we just unwrap here?
            // Don't we have the guarantee that we will get a `AddPair` before a `DeletePair`?
            if let (Some(gid1), Some(gid2)) = (
                self.graph_indices.get(pair.collider1.0),
                self.graph_indices.get(pair.collider2.0),
            ) {
                if mode == PairRemovalMode::FromIntersectionGraph
                    || (mode == PairRemovalMode::Auto && (co1.is_sensor() || co2.is_sensor()))
                {
                    let intersection = self
                        .intersection_graph
                        .remove_edge(gid1.intersection_graph_index, gid2.intersection_graph_index);

                    // Emit an intersection lost event if we had an intersection before removing the edge.
                    if let Some(mut intersection) = intersection {
                        if intersection.intersecting
                            && (co1.flags.active_events | co2.flags.active_events)
                                .contains(ActiveEvents::COLLISION_EVENTS)
                        {
                            intersection.emit_stop_event(
                                bodies,
                                colliders,
                                pair.collider1,
                                pair.collider2,
                                events,
                            )
                        }
                    }
                } else {
                    // O(1) maintenance of the persistent solver structures through the edges vec's
                    // swap-remove (with stored-position fixup) — a global rebuild
                    // is O(all pairs). If a rebuild is pending, `ContactRef`/`graph_pos` are garbage: skip it.
                    let solver_graph_valid = self.solver_graph_valid;
                    let graph = &mut self.solver_contact_graph;
                    let force_list = &mut self.force_event_pairs;
                    let force_pos = &mut self.force_event_pos;
                    let pair_solver_hints = &mut self.pair_solver_hints;
                    let num_edges = self.contact_graph.graph.edges.len();
                    let edges_ptr = self.contact_graph.graph.edges.as_mut_ptr();
                    let mut removed_index = usize::MAX;
                    let mut consistent = true;
                    let (node1, node2) = (gid1.contact_graph_index, gid2.contact_graph_index);
                    // A batch knows the edge's index; a single removal walks an adjacency list.
                    let edge = match batch.as_deref_mut() {
                        Some(batch) => batch
                            .edges
                            .remove(&edge_key(node1.index() as u32, node2.index() as u32))
                            .map(EdgeIndex::new),
                        None => self.contact_graph.graph.find_edge(node1, node2),
                    };
                    let contact_pair = edge.and_then(|edge| {
                        self.contact_graph.graph.remove_edge_with(edge, &mut |e| {
                            removed_index = e.index();
                            // Mirror the edges vec's swap_remove on the solver hints
                            // (on length mismatch — deserialized state — drop them
                            // and fall back to a full solver-graph rebuild).
                            if e.index() < pair_solver_hints.len() {
                                pair_solver_hints.swap_remove(e.index());
                            } else {
                                pair_solver_hints.clear();
                                consistent = false;
                            }

                            if e.index() >= num_edges {
                                consistent = false;
                                return;
                            }

                            // Pull the removed pair's manifolds out of the buckets. Raw ordinal
                            // access: the fixup may rewrite another manifold of this same pair via
                            // `edges_ptr`. SAFETY: runs before the swap_remove (indices live); single-threaded.
                            if solver_graph_valid {
                                unsafe {
                                    let pair: *mut ContactPair =
                                        &mut (*edges_ptr.add(e.index())).weight;
                                    let sm = (*pair).solver_manifolds_mut();
                                    let (sm_ptr, num) = (sm.as_mut_ptr(), sm.len());
                                    for ordinal in 0..num {
                                        let mdata: *mut ContactManifoldData =
                                            &mut (*sm_ptr.add(ordinal)).data;
                                        let pos = (*mdata).graph_pos;
                                        if pos.is_some() {
                                            Self::remove_and_fixup(graph, edges_ptr, pos);
                                            (*mdata).graph_pos = GraphPos::NONE;
                                        }
                                    }
                                }
                            }

                            // Force-event list: drop the removed pair's membership, then
                            // mirror the swap-remove on the back-ref array (grown at pair
                            // add so it matches the edges vec; anything else = deserialized).
                            if force_pos.len() == num_edges {
                                let cur = force_pos[e.index()];
                                if cur != u32::MAX {
                                    force_list.swap_remove(cur as usize);
                                    if (cur as usize) < force_list.len() {
                                        force_pos[force_list[cur as usize] as usize] = cur;
                                    }
                                    force_pos[e.index()] = u32::MAX;
                                }
                                force_pos.swap_remove(e.index());
                            } else {
                                force_pos.clear();
                                force_list.clear();
                                consistent = false;
                            }
                        })
                    });

                    // The edge swap-moved into the removed slot keeps its batch entry current.
                    if let Some(batch) = batch.as_deref_mut() {
                        if let Some(moved) = self.contact_graph.graph.edges.get(removed_index) {
                            let key = edge_key(
                                moved.source().index() as u32,
                                moved.target().index() as u32,
                            );
                            if let Some(index) = batch.edges.get_mut(&key) {
                                *index = removed_index as u32;
                            }
                        }
                    }
                    if !consistent {
                        // Deserialized/degenerate bookkeeping: rebuild from scratch.
                        self.solver_graph_valid = false;
                        self.force_list_valid = false;
                    } else if removed_index < self.contact_graph.graph.edges.len() {
                        // A pair was swap-moved into the removed slot: rewrite the
                        // edge index its persistent entries are keyed by.
                        let new_edge = removed_index as u32;
                        let moved = &mut self.contact_graph.graph.edges[removed_index].weight;
                        let graph = &mut self.solver_contact_graph;
                        // Same rebuild-pending gate as the removal loop above:
                        // stale `graph_pos` back-refs must not drive bucket writes.
                        if solver_graph_valid {
                            for m in moved.solver_manifolds_mut() {
                                if m.data.graph_pos.is_some() {
                                    graph.rewrite_edge(m.data.graph_pos, new_edge);
                                }
                            }
                        }
                        let fpos = self
                            .force_event_pos
                            .get(removed_index)
                            .copied()
                            .unwrap_or(u32::MAX);
                        if fpos != u32::MAX {
                            self.force_event_pairs[fpos as usize] = new_edge;
                        }
                    }

                    // Persistent islands: unlink the removed pair (if it was
                    // touching) and mirror the edges-vec swap-remove on the
                    // link-location table.
                    if removed_index != usize::MAX && num_edges > 0 {
                        if let Some(islands) = islands.as_deref_mut() {
                            islands.persistent.unlink_contact(removed_index as u32);
                            islands
                                .persistent
                                .contact_edge_removed(removed_index as u32, num_edges as u32 - 1);
                        }
                    }

                    // Emit a contact stopped event if we had a contact before removing the edge.
                    // Also wake up the dynamic bodies that were in contact.
                    if let Some(mut ctct) = contact_pair {
                        clear_pair_solver_color(&mut self.body_solver_color_masks, &mut ctct);

                        if ctct.has_any_active_contact() {
                            if let Some(islands) = islands {
                                if let Some(co_parent1) = &co1.parent {
                                    islands.wake_up(bodies, co_parent1.handle, true);
                                }

                                if let Some(co_parent2) = co2.parent {
                                    islands.wake_up(bodies, co_parent2.handle, true);
                                }
                            }

                            if (co1.flags.active_events | co2.flags.active_events)
                                .contains(ActiveEvents::COLLISION_EVENTS)
                            {
                                ctct.emit_stop_event(bodies, colliders, events);
                            }
                        }

                        // Retire the pair for reuse by `add_pair` (bounded pool).
                        // The rest of a batch is freed at its end, on the thread pool.
                        if self.retired_pairs.len() < RETIRED_PAIRS_MAX {
                            self.retired_pairs.push(ctct);
                        } else if let Some(batch) = batch {
                            batch.dropped.push(ctct);
                        }
                    }
                }
            }
        }
    }

    #[profiling::function]
    fn add_pair(
        &mut self,
        colliders: &ColliderSet,
        pair: &ColliderPair,
        batch: Option<&mut PairBatch>,
    ) {
        if let (Some(co1), Some(co2)) =
            (colliders.get(pair.collider1), colliders.get(pair.collider2))
        {
            // These colliders have no parents - continue.

            let (gid1, gid2) = self.graph_indices.ensure_pair_exists(
                pair.collider1.0,
                pair.collider2.0,
                ColliderGraphIndices::invalid(),
            );

            if co1.is_sensor() || co2.is_sensor() {
                // NOTE: the collider won't have a graph index as long
                // as it does not interact with anything.
                if !InteractionGraph::<(), ()>::is_graph_index_valid(gid1.intersection_graph_index)
                {
                    gid1.intersection_graph_index =
                        self.intersection_graph.graph.add_node(pair.collider1);
                }

                if !InteractionGraph::<(), ()>::is_graph_index_valid(gid2.intersection_graph_index)
                {
                    gid2.intersection_graph_index =
                        self.intersection_graph.graph.add_node(pair.collider2);
                }

                if self
                    .intersection_graph
                    .graph
                    .find_edge(gid1.intersection_graph_index, gid2.intersection_graph_index)
                    .is_none()
                {
                    let _ = self.intersection_graph.add_edge(
                        gid1.intersection_graph_index,
                        gid2.intersection_graph_index,
                        IntersectionPair::new(),
                    );
                }
            } else {
                // NOTE: same code as above, but for the contact graph.
                // TODO: refactor both pieces of code somehow?

                // NOTE: the collider won't have a graph index as long
                // as it does not interact with anything.
                if !InteractionGraph::<(), ()>::is_graph_index_valid(gid1.contact_graph_index) {
                    gid1.contact_graph_index = self.contact_graph.graph.add_node(pair.collider1);
                }

                if !InteractionGraph::<(), ()>::is_graph_index_valid(gid2.contact_graph_index) {
                    gid2.contact_graph_index = self.contact_graph.graph.add_node(pair.collider2);
                }

                let linked = match batch {
                    // Registers the edge in the same lookup: it is added right below, at the
                    // end of the edges vec.
                    Some(batch) => {
                        let key = edge_key(
                            gid1.contact_graph_index.index() as u32,
                            gid2.contact_graph_index.index() as u32,
                        );
                        let next = self.contact_graph.graph.edges.len() as u32;
                        match batch.edges.entry(key) {
                            Entry::Occupied(_) => true,
                            Entry::Vacant(slot) => {
                                slot.insert(next);
                                false
                            }
                        }
                    }
                    None => self
                        .contact_graph
                        .graph
                        .find_edge(gid1.contact_graph_index, gid2.contact_graph_index)
                        .is_some(),
                };
                if !linked {
                    let interaction = if let Some(mut retired) = self.retired_pairs.pop() {
                        retired.reset_for_reuse(pair.collider1, pair.collider2);
                        retired
                    } else {
                        ContactPair::new(pair.collider1, pair.collider2)
                    };
                    // Keep the solver hints aligned with the edges vec at all times: add/remove
                    // events interleave within a step, so deferred growth would desync the swap_remove
                    // mirroring. On mismatch (deserialized), drop them — they rebuild lazily.
                    if self.pair_solver_hints.len() == self.contact_graph.graph.edges.len() {
                        self.pair_solver_hints.push(0);
                    } else {
                        self.pair_solver_hints.clear();
                    }
                    // Same for the force-event back-ref array: the O(1) removal maintenance
                    // mirrors the edges vec's swap_remove on it, so it must track the edge
                    // count exactly (not lazily at the next maintenance).
                    if self.force_event_pos.len() == self.contact_graph.graph.edges.len() {
                        self.force_event_pos.push(u32::MAX);
                    } else {
                        self.force_event_pos.clear();
                        self.force_event_pairs.clear();
                        self.force_list_valid = false;
                    }
                    let _ = self.contact_graph.add_edge(
                        gid1.contact_graph_index,
                        gid2.contact_graph_index,
                        interaction,
                    );
                }
            }
        }
    }

    pub(crate) fn register_pairs(
        &mut self,
        mut islands: Option<&mut IslandManager>,
        colliders: &ColliderSet,
        bodies: &mut RigidBodySet,
        broad_phase_events: &[BroadPhasePairEvent],
        events: &dyn EventHandler,
    ) {
        // Adding a pair checks that its colliders are not linked yet and removing one finds
        // its edge; both walk a node's adjacency list, which is O(degree). A pile-up
        // (hundreds of colliders that all start touching each other at once: ~n²/2 new
        // pairs, each node gaining ~n edges) would cost O(n³) to add, and as much again
        // to remove when the pile comes apart. Large batches instead look the pairs up in a
        // map of the existing contact edges around the nodes they touch, kept up to date
        // while the events apply (the edge indices it holds follow the swap-removes, so
        // the edges and everything mirroring them end exactly as without it).
        let num_adds = broad_phase_events
            .iter()
            .filter(|e| matches!(e, BroadPhasePairEvent::AddPair(_)))
            .count();
        let num_removes = broad_phase_events.len() - num_adds;
        // A large run of removals at the end of the events (the broad phase sends its new pairs
        // first, then its stale ones) that takes at least half of the pairs is removed in bulk
        // (see `remove_pairs_in_bulk`); the events before it go through the loop below.
        let bulk_removals = num_removes >= LARGE_PAIR_BATCH
            && num_removes * 2 >= self.contact_graph.graph.edges.len()
            && broad_phase_events[num_adds..]
                .iter()
                .all(|e| matches!(e, BroadPhasePairEvent::DeletePair(_)));
        #[cfg(test)]
        let bulk_removals = bulk_removals && !self.one_by_one_removals;
        let (looped_events, bulk_events) = if bulk_removals {
            broad_phase_events.split_at(num_adds)
        } else {
            (broad_phase_events, &[][..])
        };
        let mut batch = core::mem::take(&mut self.pair_batch);
        let batched =
            num_adds >= LARGE_PAIR_BATCH || (num_removes >= LARGE_PAIR_BATCH && !bulk_removals);
        if batched {
            batch.edges.clear();
            batch.nodes.clear();
            for event in looped_events {
                let (BroadPhasePairEvent::AddPair(pair) | BroadPhasePairEvent::DeletePair(pair)) =
                    event;
                for h in [pair.collider1, pair.collider2] {
                    if let Some(gid) = self.graph_indices.get(h.0) {
                        if InteractionGraph::<(), ()>::is_graph_index_valid(gid.contact_graph_index)
                        {
                            batch.nodes.push(gid.contact_graph_index.index() as u32);
                        }
                    }
                }
            }
            batch.nodes.sort_unstable();
            batch.nodes.dedup();
            let graph = &self.contact_graph.graph;
            let PairBatch { edges, nodes, .. } = &mut batch;
            if nodes.len() * 2 >= graph.nodes.len() {
                // Most nodes: every edge, in one pass over the edges vec instead of a
                // scattered walk of each node's list (which meets every edge twice). The
                // extra entries are never looked up.
                edges.reserve(graph.edges.len());
                for (i, edge) in graph.edges.iter().enumerate() {
                    let key = edge_key(edge.source().index() as u32, edge.target().index() as u32);
                    edges.insert(key, i as u32);
                }
            } else {
                for &a in nodes.iter() {
                    graph.for_each_edge(NodeIndex::new(a), |edge, b| {
                        edges.insert(edge_key(a, b.index() as u32), edge.index() as u32);
                    });
                }
            }
        }

        // Each removal keeps the persistent solver graph and force-event list current, at a
        // few scattered writes per manifold. When most of the pairs go (a pile coming apart:
        // ~109,000 of ~125,000), rebuilding both from the remaining ones at the next
        // maintenance is cheaper. The rebuilt graph orders the contacts by edge, so the
        // step's results differ from the incremental path's but still depend only on the
        // events, not on the thread count.
        if num_removes >= LARGE_PAIR_BATCH
            && num_removes * 2 >= self.contact_graph.graph.edges.len()
        {
            self.solver_graph_valid = false;
            self.force_list_valid = false;
        }
        if num_removes >= LARGE_PAIR_BATCH && !bulk_removals {
            // Room for the removed pairs the retired-pair pool cannot take.
            batch.dropped.reserve(num_removes.saturating_sub(
                RETIRED_PAIRS_MAX - self.retired_pairs.len().min(RETIRED_PAIRS_MAX),
            ));
        }
        // Ember: a pile-up registers ~125,000 pairs at once. Growing the edge
        // vector by doubling copied it several times and faulted its pages in
        // on this thread (~36 MB of 288-byte edges); reserve once, with the
        // pages faulted in on the thread pool, and size the side vectors too.
        if num_adds >= LARGE_PAIR_BATCH {
            crate::utils::reserve_prefaulted(&mut self.contact_graph.graph.edges, num_adds);
            batch.edges.reserve(num_adds);
            self.pair_solver_hints.reserve(num_adds);
            self.force_event_pos.reserve(num_adds);
        }
        for event in looped_events {
            match event {
                BroadPhasePairEvent::AddPair(pair) => {
                    self.add_pair(colliders, pair, batched.then_some(&mut batch));
                }
                BroadPhasePairEvent::DeletePair(pair) => {
                    self.remove_pair(
                        islands.as_deref_mut(),
                        colliders,
                        bodies,
                        pair,
                        events,
                        PairRemovalMode::Auto,
                        batched.then_some(&mut batch),
                    );
                }
            }
        }
        batch.edges.clear();
        batch.free_dropped();
        self.pair_batch = batch;
        if bulk_removals {
            self.remove_pairs_in_bulk(islands, colliders, bodies, bulk_events, events);
        }
    }

    /// Ember: removes the pairs of `removals` (`DeletePair` events) like one
    /// [`Self::remove_pair`] per event would, when they are at least half of the contact
    /// pairs. The pairs' events, wake-ups, colours and island unlinks follow in event order;
    /// then the contact graph drops them in one pass
    /// ([`crate::data::graph::Graph::remove_edges_in_bulk`]), freeing their buffers on the
    /// thread pool, and the tables mirroring the edges vec follow its moves. A pile coming
    /// apart (~109,000 of ~125,000 pairs) spent most of the one-by-one removals on cache
    /// misses: unlinking each large edge, moving the last one into its slot, moving the
    /// pair out, and the mirrored tables. The solver graph is left invalid (the caller's
    /// condition for removing half of the pairs already forces its rebuild).
    fn remove_pairs_in_bulk(
        &mut self,
        mut islands: Option<&mut IslandManager>,
        colliders: &ColliderSet,
        bodies: &mut RigidBodySet,
        removals: &[BroadPhasePairEvent],
        events: &dyn EventHandler,
    ) {
        const NONE: u32 = u32::MAX;
        debug_assert!(!self.solver_graph_valid && !self.force_list_valid);
        let num_edges = self.contact_graph.graph.edges.len();

        // Each pair's contact edge, by joining the events with the sorted edge keys.
        let edges = &self.contact_graph.graph.edges;
        let key_of = |(i, e): (usize, &crate::data::graph::Edge<ContactPair>)| {
            let key = edge_key(e.source().index() as u32, e.target().index() as u32);
            (key, i as u32)
        };
        #[cfg(feature = "parallel")]
        let keys: Vec<(u64, u32)> = {
            use rayon::prelude::*;
            let mut keys: Vec<_> = edges
                .par_iter()
                .with_min_len(4096)
                .enumerate()
                .map(key_of)
                .collect();
            keys.par_sort_unstable();
            keys
        };
        #[cfg(not(feature = "parallel"))]
        let keys: Vec<(u64, u32)> = {
            let mut keys: Vec<_> = edges.iter().enumerate().map(key_of).collect();
            keys.sort_unstable();
            keys
        };
        let target = |event: &BroadPhasePairEvent| -> PairTarget {
            let (BroadPhasePairEvent::AddPair(pair) | BroadPhasePairEvent::DeletePair(pair)) =
                event;
            let (Some(co1), Some(co2)) =
                (colliders.get(pair.collider1), colliders.get(pair.collider2))
            else {
                return PairTarget::Skip;
            };
            let (Some(gid1), Some(gid2)) = (
                self.graph_indices.get(pair.collider1.0),
                self.graph_indices.get(pair.collider2.0),
            ) else {
                return PairTarget::Skip;
            };
            if co1.is_sensor() || co2.is_sensor() {
                return PairTarget::Sensor;
            }
            let key = edge_key(
                gid1.contact_graph_index.index() as u32,
                gid2.contact_graph_index.index() as u32,
            );
            let Ok(at) = keys.binary_search_by_key(&key, |&(k, _)| k) else {
                return PairTarget::Skip;
            };
            // What the serial loop needs of the pair, read here on the thread pool: each pair
            // is a cache miss or two (its edge, its manifolds).
            let edge = keys[at].1;
            let pair = &self.contact_graph.graph.edges[edge as usize].weight;
            let (color, color_bodies) = pair
                .rigid()
                .map_or((SOLVER_COLOR_UNCOLORED, [NONE; 2]), |rigid| {
                    (rigid.solver_color, rigid.solver_color_bodies)
                });
            PairTarget::Edge(RemovedPair {
                edge,
                active: pair.has_any_active_contact(),
                color,
                color_bodies,
            })
        };
        #[cfg(feature = "parallel")]
        let targets: Vec<PairTarget> = {
            use rayon::prelude::*;
            removals.par_iter().with_min_len(1024).map(target).collect()
        };
        #[cfg(not(feature = "parallel"))]
        let targets: Vec<PairTarget> = removals.iter().map(target).collect();
        drop(keys);

        // In event order: what each removal does besides moving edges. A pair named twice
        // is removed by its first event, like the edge map of `register_pairs` does. The
        // island unlinks run first, in one loop that keeps their tables in cache: they touch
        // nothing the second loop (wake-ups, events, sensor pairs) reads.
        let mut taken = vec![false; num_edges];
        let mut removed = Vec::with_capacity(removals.len());
        // The events that remove something, in order.
        let mut acting = Vec::with_capacity(removals.len());
        for (i, target) in targets.iter().enumerate() {
            match *target {
                PairTarget::Skip => {}
                PairTarget::Sensor => acting.push(i as u32),
                PairTarget::Edge(RemovedPair { edge, .. }) => {
                    if !core::mem::replace(&mut taken[edge as usize], true) {
                        removed.push(edge);
                        acting.push(i as u32);
                        // Persistent islands: unlink the removed pair under its old index (the
                        // table is renumbered below).
                        if let Some(islands) = islands.as_deref_mut() {
                            islands.persistent.unlink_contact(edge);
                        }
                    }
                }
            }
        }
        let mut num_removed = 0;
        for &i in &acting {
            let (BroadPhasePairEvent::AddPair(pair) | BroadPhasePairEvent::DeletePair(pair)) =
                &removals[i as usize];
            let PairTarget::Edge(removed_pair) = targets[i as usize] else {
                // Sensor pairs leave the intersection graph as usual, between the contact
                // pairs' events.
                self.remove_pair(
                    islands.as_deref_mut(),
                    colliders,
                    bodies,
                    pair,
                    events,
                    PairRemovalMode::FromIntersectionGraph,
                    None,
                );
                continue;
            };
            // The stop events read the pairs: fetch them ahead (a cache miss each).
            if let Some(&ahead) = removed.get(num_removed + 8) {
                let edges = &self.contact_graph.graph.edges;
                crate::utils::prefetch_read::<0, _>(&edges[ahead as usize].weight.event_status);
            }
            num_removed += 1;
            let (Some(co1), Some(co2)) =
                (colliders.get(pair.collider1), colliders.get(pair.collider2))
            else {
                continue;
            };
            // The pair's colour bits leave its bodies' masks (see `clear_pair_solver_color`;
            // the pair itself is dropped or reset for reuse).
            if removed_pair.color < SOLVER_COLOR_OVERFLOW {
                for id in removed_pair.color_bodies {
                    if let Some(mask) = self.body_solver_color_masks.get_mut(id as usize) {
                        *mask &= !(1u128 << removed_pair.color);
                    }
                }
            }
            // Emit a contact stopped event if we had a contact before removing the edge.
            // Also wake up the dynamic bodies that were in contact.
            if removed_pair.active {
                if let Some(islands) = islands.as_deref_mut() {
                    if let Some(co_parent1) = &co1.parent {
                        islands.wake_up(bodies, co_parent1.handle, true);
                    }
                    if let Some(co_parent2) = co2.parent {
                        islands.wake_up(bodies, co_parent2.handle, true);
                    }
                }
                if (co1.flags.active_events | co2.flags.active_events)
                    .contains(ActiveEvents::COLLISION_EVENTS)
                {
                    let ctct = &mut self.contact_graph.graph.edges[removed_pair.edge as usize];
                    clear_pair_solver_color(&mut [], &mut ctct.weight);
                    ctct.weight.emit_stop_event(bodies, colliders, events);
                }
            }
        }
        drop(taken);
        if removed.is_empty() {
            return;
        }

        // The removed pairs go: the first ones the retired-pair pool has room for are kept
        // for reuse, in event order, the others are freed.
        let room = RETIRED_PAIRS_MAX.saturating_sub(self.retired_pairs.len());
        let (retired, moves) = self
            .contact_graph
            .graph
            .remove_edges_in_bulk(&removed, room);
        self.retired_pairs.extend(retired);

        // The tables mirroring the edges vec follow its moves.
        if self.pair_solver_hints.len() == num_edges {
            let hints = &self.pair_solver_hints;
            self.pair_solver_hints = moves.old_index.iter().map(|&o| hints[o as usize]).collect();
        } else {
            self.pair_solver_hints.clear();
        }
        if self.force_event_pos.len() == num_edges {
            // Drop the removed pairs from the force-event list (as one swap-remove each, in
            // removal order, under the old indices), then renumber.
            let (list, pos) = (&mut self.force_event_pairs, &mut self.force_event_pos);
            for &edge in &removed {
                let cur = pos[edge as usize];
                if cur != NONE {
                    list.swap_remove(cur as usize);
                    if (cur as usize) < list.len() {
                        pos[list[cur as usize] as usize] = cur;
                    }
                    pos[edge as usize] = NONE;
                }
            }
            let mut new_index = vec![NONE; num_edges];
            for (new, &old) in moves.old_index.iter().enumerate() {
                new_index[old as usize] = new as u32;
            }
            for edge in list.iter_mut() {
                *edge = new_index[*edge as usize];
            }
            *pos = moves.old_index.iter().map(|&o| pos[o as usize]).collect();
        } else {
            self.force_event_pos.clear();
            self.force_event_pairs.clear();
        }
        if let Some(islands) = islands {
            islands.persistent.contact_edges_removed_in_bulk(&moves);
        }
    }
}

/// Where a removal of [`NarrowPhase::remove_pairs_in_bulk`] applies.
#[derive(Copy, Clone)]
enum PairTarget {
    /// Nowhere: a collider or its graph index is gone, or the pair has no contact edge.
    Skip,
    /// The intersection graph.
    Sensor,
    /// This contact edge.
    Edge(RemovedPair),
}

/// A contact edge [`NarrowPhase::remove_pairs_in_bulk`] removes, with what it needs of its
/// pair.
#[derive(Copy, Clone)]
struct RemovedPair {
    edge: u32,
    /// Whether the pair has an active contact (see `ContactPair::has_any_active_contact`).
    active: bool,
    /// The pair's solver colour and the bodies whose masks hold it.
    color: u8,
    color_bodies: [u32; 2],
}

/// The workspaces of a large batch of pair additions and removals (see
/// [`NarrowPhase::register_pairs`]).
#[derive(Clone, Default)]
pub(super) struct PairBatch {
    /// The contact edges around the nodes the batch touches: the key of their node pair
    /// ([`edge_key`]) to their index in the edges vec.
    edges: HashMap<u64, u32>,
    /// Those nodes.
    nodes: Vec<u32>,
    /// The removed pairs the retired-pair pool had no room for, freed together at the
    /// end of the batch: a pile coming apart drops ~100,000 pairs, each with a few
    /// buffers.
    dropped: Vec<ContactPair>,
}

impl PairBatch {
    /// Frees the dropped pairs, on the thread pool when there are many.
    fn free_dropped(&mut self) {
        #[cfg(feature = "parallel")]
        if self.dropped.len() >= 4096 && rayon::current_num_threads() > 1 {
            use rayon::prelude::*;
            self.dropped.par_drain(..).with_min_len(512).for_each(drop);
        }
        self.dropped.clear();
        // A pile's worth of room is not kept between batches.
        if self.dropped.capacity() > RETIRED_PAIRS_MAX {
            self.dropped = Vec::new();
        }
    }
}

/// At or above this many new pairs, or this many removed pairs, in one step the pairs are
/// looked up in a map instead of by walking adjacency lists (see
/// [`NarrowPhase::register_pairs`]).
const LARGE_PAIR_BATCH: usize = 256;

/// The most removed pairs kept for reuse by [`NarrowPhase::add_pair`].
const RETIRED_PAIRS_MAX: usize = 2048;

/// The order-independent key of the contact-graph edge between nodes `a` and `b`.
#[inline]
fn edge_key(a: u32, b: u32) -> u64 {
    ((a.min(b) as u64) << 32) | a.max(b) as u64
}
