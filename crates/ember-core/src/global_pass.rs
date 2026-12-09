//! The full pass of [`World::update_global_transforms`](crate::World::update_global_transforms):
//! every [`GlobalTransform`] recomputed from the hierarchy at once.
//!
//! It runs when much of the world moved since the last update, which a
//! crowd of animated characters does every frame (5000 skinned foxes are
//! 140,000 entities, nearly all of them bones). The hierarchy rarely changes
//! between those frames, so the pass keeps its layout from one frame to the
//! next: every entity's ECS handle, id and parent link in *depth-first
//! order* (each entity followed by its whole subtree, so a parent always
//! comes before its children and a character's skeleton stays together in
//! memory), each entity's parent slot, and the subtrees to share out. A
//! frame then
//!
//! 1. walks the slots in order, reading each local transform through its
//!    handle (checking that the entity and its parent link are still the
//!    ones laid out) and multiplying it by its parent's world transform,
//!    computed earlier in the walk;
//! 2. stores the results.
//!
//! The layout (an id lookup per parent and a cycle-safe walk) is only
//! rebuilt when something was spawned, despawned or re-parented. Checking
//! every entity's id and parent link costs as much as a third of the walk
//! (two more components read per entity), so it is only done when the
//! world's *hierarchy epoch* changed since the last check: the world bumps
//! it on every edit that may change a parent link (and on raw ECS access);
//! otherwise each handle is only checked to still be alive. In a large
//! world (from [`PARALLEL_MIN`] entities) both steps run on rayon's thread
//! pool: the first computes the few entities above the first depth that
//! holds many subtrees, then those subtrees (the characters) in parallel.
//! The pass is memory bound (a crowd's bones are read and written once a
//! frame), so the local transforms are read as they are needed instead of
//! being gathered into a buffer first: that buffer was written and read
//! again for every entity.
//! Every result is a product of the same factors in the same order on any
//! number of threads, so the output is identical. The buffers are kept as
//! well: allocating them anew made every frame touch fresh memory (20 MB at
//! 140,000 entities), which cost more than the arithmetic.

use glam::{Affine3A, Vec3};
use hecs::Entity;
use rayon::prelude::*;

use crate::components::{GlobalTransform, Parent, Transform};
use crate::world::Uid;
use crate::{EntityId, IdMap};

/// `links` value of an entity without a (live) parent.
const ROOT: u32 = u32::MAX;
/// `links` value of an entity in or below a parent cycle (only possible
/// through raw ECS edits): treated as a root, its local transform taken as
/// is.
const TRAPPED: u32 = u32::MAX - 1;
/// `slot_of` value of an ECS index without a slot.
const NO_SLOT: u32 = u32::MAX;
/// Entities from which the pass runs on the thread pool.
pub(crate) const PARALLEL_MIN: usize = 8192;
/// Entities per parallel work item.
const CHUNK: usize = 1024;
/// Subtrees per thread that make a depth worth splitting the computation at.
const SUBTREES_PER_THREAD: usize = 4;
/// Fewest subtrees per parallel work item (a character is a few dozen
/// entities: one item each would cost more in scheduling than it computes).
const SUBTREES_PER_JOB: usize = 8;

/// Layout and buffers of the full transform pass (see the module docs).
#[derive(Debug, Default)]
pub(crate) struct GlobalPass {
    /// Entities with a [`Uid`], in depth-first order (slot order).
    entities: Vec<Entity>,
    /// Their ids.
    ids: Vec<EntityId>,
    /// Their parent links, as the [`Parent`] components say.
    parents: Vec<Option<EntityId>>,
    /// Each slot's parent slot (always an earlier one), [`ROOT`] or
    /// [`TRAPPED`].
    links: Vec<u32>,
    /// Slots above the split depth (see the module docs), ascending.
    top: Vec<u32>,
    /// Slot ranges of the subtrees rooted at the split depth, ascending.
    subtrees: Vec<(u32, u32)>,
    /// ECS entity index -> slot, or [`NO_SLOT`].
    slot_of: Vec<u32>,
    /// The world transforms this frame.
    worlds: Vec<Packed>,
    /// The layout describes the world's current entities.
    laid_out: bool,
    /// The world's hierarchy epoch when every slot's id and parent link
    /// were last checked against the layout (see the module docs).
    checked: Option<u64>,
    /// Run on the thread pool whatever the world's size (tests).
    pub(crate) force_parallel: bool,
    /// Layouts built so far (tests).
    pub(crate) layouts: usize,
}

impl GlobalPass {
    /// Forgets the layout: the next run rebuilds it (raw ECS access can
    /// change what the ids map to).
    pub(crate) fn invalidate(&mut self) {
        self.laid_out = false;
    }

    /// Recomputes and stores every entity's [`GlobalTransform`]; entities
    /// without one get it inserted. `index` maps ids to ECS entities;
    /// `epoch` is the world's hierarchy epoch (see the module docs).
    pub(crate) fn run(&mut self, ecs: &mut hecs::World, index: &IdMap<Entity>, epoch: u64) {
        let parallel = self.force_parallel || index.len() >= PARALLEL_MIN;
        let current = {
            let _scope = crate::profiler::scope("transforms: compute");
            let checked = self.checked != Some(epoch);
            self.laid_out
                && self.entities.len() == index.len()
                && self.compute(ecs, parallel, checked)
        };
        if !current {
            let _scope = crate::profiler::scope("transforms: lay out");
            self.lay_out(ecs, index);
            let found = self.compute(ecs, parallel, false);
            debug_assert!(found, "a fresh layout matches the world");
        }
        // Every slot was checked (or laid out) at this epoch.
        self.checked = Some(epoch);
        let _scope = crate::profiler::scope("transforms: write");
        self.write(ecs, parallel);
    }

    fn slot(&self, e: Entity) -> Option<usize> {
        match self.slot_of.get(e.id() as usize) {
            Some(&i) if i != NO_SLOT => Some(i as usize),
            _ => None,
        }
    }

    /// Lays out the world's current entities in depth-first order.
    fn lay_out(&mut self, ecs: &hecs::World, index: &IdMap<Entity>) {
        const PENDING: u8 = 0;
        const VISITING: u8 = 1;
        const DONE: u8 = 2;
        const CYCLE: u8 = 3;
        self.layouts += 1;
        // The entities in ECS order first.
        let mut entities: Vec<Entity> = Vec::with_capacity(index.len());
        let mut ids = Vec::with_capacity(index.len());
        let mut parents = Vec::with_capacity(index.len());
        for (e, uid, p) in ecs.query::<(Entity, &Uid, Option<&Parent>)>().iter() {
            entities.push(e);
            ids.push(uid.0);
            parents.push(p.map(|p| p.0));
        }
        // Positions are found by the ECS entity's dense index rather than
        // through a map of ids: only children look their parent up in
        // `index`.
        let span = entities
            .iter()
            .map(|e| e.id() as usize + 1)
            .max()
            .unwrap_or(0);
        let mut position = vec![NO_SLOT; span];
        for (i, e) in entities.iter().enumerate() {
            position[e.id() as usize] = i as u32;
        }
        // A parent that does not exist makes the entity a root.
        let mut links: Vec<u32> = parents
            .iter()
            .map(|p| {
                p.and_then(|p| index.get(&p))
                    .and_then(|e| position.get(e.id() as usize).copied())
                    .filter(|&i| i != NO_SLOT)
                    .unwrap_or(ROOT)
            })
            .collect();

        // Depths, walking each chain up to a root, a known ancestor or a
        // cycle.
        let mut state = vec![PENDING; entities.len()];
        let mut depth = vec![0u32; entities.len()];
        let mut chain: Vec<usize> = Vec::new();
        for start in 0..entities.len() {
            if state[start] != PENDING {
                continue;
            }
            chain.clear();
            let mut cur = start;
            // Depth of the chain's last (topmost) entity, or `None` for a
            // cycle.
            let base = loop {
                match state[cur] {
                    DONE => break Some(depth[cur] + 1),
                    VISITING | CYCLE => break None,
                    _ => {}
                }
                state[cur] = VISITING;
                chain.push(cur);
                match links[cur] {
                    ROOT => break Some(0),
                    p => cur = p as usize,
                }
            };
            match base {
                Some(mut d) => {
                    for &i in chain.iter().rev() {
                        state[i] = DONE;
                        depth[i] = d;
                        d += 1;
                    }
                }
                None => {
                    for &i in &chain {
                        log::warn!(
                            "entity {} is part of (or below) a parent cycle; treating it as a root",
                            ids[i]
                        );
                        state[i] = CYCLE;
                        links[i] = TRAPPED;
                    }
                }
            }
        }

        // Children lists (in ECS order), then slots depth first from every
        // root in ECS order; entities in a cycle are roots.
        let n = entities.len();
        let mut first_child = vec![0u32; n + 1];
        for &l in &links {
            if l != ROOT && l != TRAPPED {
                first_child[l as usize + 1] += 1;
            }
        }
        for i in 1..first_child.len() {
            first_child[i] += first_child[i - 1];
        }
        let mut fill = first_child.clone();
        let mut children = vec![0u32; first_child[n] as usize];
        for (i, &l) in links.iter().enumerate() {
            if l != ROOT && l != TRAPPED {
                children[fill[l as usize] as usize] = i as u32;
                fill[l as usize] += 1;
            }
        }
        let mut slot_at = vec![0u32; n];
        let mut next_slot = 0u32;
        let mut stack: Vec<u32> = Vec::new();
        for root in (0..n).filter(|&i| links[i] == ROOT || links[i] == TRAPPED) {
            stack.push(root as u32);
            while let Some(i) = stack.pop() {
                let i = i as usize;
                slot_at[i] = next_slot;
                next_slot += 1;
                let kids = &children[first_child[i] as usize..first_child[i + 1] as usize];
                stack.extend(kids.iter().rev());
            }
        }
        // The split: the shallowest depth with enough subtrees to share out.
        let mut per_depth: Vec<usize> = Vec::new();
        for &d in &depth {
            let d = d as usize;
            if per_depth.len() <= d {
                per_depth.resize(d + 1, 0);
            }
            per_depth[d] += 1;
        }
        let wanted = rayon::current_num_threads().saturating_mul(SUBTREES_PER_THREAD);
        let split = per_depth
            .iter()
            .position(|&c| c >= wanted)
            .unwrap_or(per_depth.len()) as u32;
        // Subtree sizes, children before parents.
        let mut size = vec![1u32; n];
        let mut by_slot = vec![0u32; n];
        for (i, &s) in slot_at.iter().enumerate() {
            by_slot[s as usize] = i as u32;
        }
        for &i in by_slot.iter().rev() {
            let l = links[i as usize];
            if l != ROOT && l != TRAPPED {
                size[l as usize] += size[i as usize];
            }
        }
        self.top.clear();
        self.subtrees.clear();
        for &i in &by_slot {
            let (i, s) = (i as usize, slot_at[i as usize]);
            match depth[i].cmp(&split) {
                std::cmp::Ordering::Less => self.top.push(s),
                std::cmp::Ordering::Equal => self.subtrees.push((s, s + size[i])),
                std::cmp::Ordering::Greater => {}
            }
        }
        self.entities.clear();
        self.entities.resize(n, Entity::DANGLING);
        self.ids.clear();
        self.ids.resize(n, EntityId::INVALID);
        self.parents.clear();
        self.parents.resize(n, None);
        self.links.clear();
        self.links.resize(n, ROOT);
        self.slot_of.clear();
        self.slot_of.resize(span, NO_SLOT);
        for (i, &s) in slot_at.iter().enumerate() {
            let s = s as usize;
            self.entities[s] = entities[i];
            self.ids[s] = ids[i];
            self.parents[s] = parents[i];
            self.links[s] = match links[i] {
                ROOT | TRAPPED => links[i],
                p => slot_at[p as usize],
            };
            self.slot_of[entities[i].id() as usize] = s as u32;
        }
        self.laid_out = true;
    }

    /// World transforms from the local ones, parents first, reading each
    /// local transform as its slot is reached; `false` if an entity of the
    /// layout is gone or, when `checked`, has another id or parent link (the
    /// results are then incomplete).
    fn compute(&mut self, ecs: &mut hecs::World, parallel: bool, checked: bool) -> bool {
        let mut worlds = std::mem::take(&mut self.worlds);
        worlds.resize(self.entities.len(), Packed::IDENTITY);
        let entities = &self.entities;
        let complete = if checked {
            let view = ecs.view_mut::<(&Uid, Option<&Transform>, Option<&Parent>)>();
            let (ids, parents) = (&self.ids, &self.parents);
            // The local transform of slot `k`, if its entity is the one laid out.
            let local = |k: usize| match view.get(entities[k]) {
                Some((uid, t, p)) if uid.0 == ids[k] && p.map(|p| p.0) == parents[k] => {
                    Some(t.map_or(Affine3A::IDENTITY, Transform::to_affine))
                }
                _ => None,
            };
            self.multiply(&mut worlds, parallel, local)
        } else {
            let view = ecs.view_mut::<Option<&Transform>>();
            // The local transform of slot `k`, if its entity is alive.
            let local = |k: usize| {
                view.get(entities[k])
                    .map(|t| t.map_or(Affine3A::IDENTITY, Transform::to_affine))
            };
            self.multiply(&mut worlds, parallel, local)
        };
        self.worlds = worlds;
        complete
    }

    /// The walk of [`GlobalPass::compute`], with `local` giving each slot's
    /// local transform (`None` stops it: the layout is out of date).
    fn multiply(
        &self,
        worlds: &mut [Packed],
        parallel: bool,
        local: impl Fn(usize) -> Option<Affine3A> + Sync,
    ) -> bool {
        let links = &self.links;
        if !parallel || self.subtrees.is_empty() {
            for k in 0..worlds.len() {
                let Some(l) = local(k) else {
                    return false;
                };
                worlds[k] = world_at(links[k], l, |p| worlds[p].get()).into();
            }
            return true;
        }
        for &k in &self.top {
            let k = k as usize;
            let Some(l) = local(k) else {
                return false;
            };
            worlds[k] = world_at(links[k], l, |p| worlds[p].get()).into();
        }
        // Each subtree's slice, with the world transform of its root's
        // parent (a top entity, computed above).
        let mut jobs: Vec<(usize, Affine3A, &mut [Packed])> =
            Vec::with_capacity(self.subtrees.len());
        let bases: Vec<Affine3A> = self
            .subtrees
            .iter()
            .map(|&(start, _)| match links[start as usize] {
                ROOT | TRAPPED => Affine3A::IDENTITY,
                p => worlds[p as usize].get(),
            })
            .collect();
        let mut rest: &mut [Packed] = worlds;
        let mut at = 0;
        for (&(start, end), &base) in self.subtrees.iter().zip(&bases) {
            let (start, end) = (start as usize, end as usize);
            let tail = &mut std::mem::take(&mut rest)[start - at..];
            let (mine, tail) = tail.split_at_mut(end - start);
            rest = tail;
            at = end;
            jobs.push((start, base, mine));
        }
        jobs.into_par_iter()
            .with_min_len(SUBTREES_PER_JOB)
            .all(|(start, base, out)| {
                for j in 0..out.len() {
                    let Some(l) = local(start + j) else {
                        return false;
                    };
                    out[j] = world_at(links[start + j], l, |p| {
                        p.checked_sub(start).map_or(base, |i| out[i].get())
                    })
                    .into();
                }
                true
            })
    }

    /// Stores the world transforms (and inserts the missing ones).
    fn write(&self, ecs: &mut hecs::World, parallel: bool) {
        let store = |e: Entity, g: &mut GlobalTransform| {
            if let Some(i) = self.slot(e) {
                g.0 = self.worlds[i].get();
            }
        };
        if parallel {
            let batches: Vec<_> = ecs
                .query_mut::<(Entity, &mut GlobalTransform)>()
                .into_iter_batched(CHUNK as u32)
                .collect();
            batches
                .into_par_iter()
                .for_each(|batch| batch.for_each(|(e, g)| store(e, g)));
        } else {
            for (e, g) in ecs.query_mut::<(Entity, &mut GlobalTransform)>() {
                store(e, g);
            }
        }
        let missing: Vec<(Entity, Affine3A)> = ecs
            .query::<(Entity, &Uid)>()
            .without::<&GlobalTransform>()
            .iter()
            .filter_map(|(e, _)| self.slot(e).map(|i| (e, self.worlds[i].get())))
            .collect();
        for (e, m) in missing {
            let _ = ecs.insert_one(e, GlobalTransform(m));
        }
    }
}

/// A world transform as the pass keeps it between computing and storing it:
/// an [`Affine3A`]'s four columns without their padding lanes (48 bytes
/// instead of 64). The buffer is written and read again for every entity of
/// a frame, more than the processor's caches hold, so the smaller entries
/// are a quarter less memory traffic; the values are the same bits.
#[derive(Clone, Copy, Debug)]
struct Packed([Vec3; 4]);

impl Packed {
    const IDENTITY: Self = Self([Vec3::X, Vec3::Y, Vec3::Z, Vec3::ZERO]);

    #[inline]
    fn get(self) -> Affine3A {
        let [x, y, z, w] = self.0;
        Affine3A::from_cols(x.into(), y.into(), z.into(), w.into())
    }
}

impl From<Affine3A> for Packed {
    #[inline]
    fn from(m: Affine3A) -> Self {
        Self([
            m.matrix3.x_axis.into(),
            m.matrix3.y_axis.into(),
            m.matrix3.z_axis.into(),
            m.translation.into(),
        ])
    }
}

/// The world transform of a slot with parent link `link` and local
/// transform `local`, given the world transform of any parent slot. Roots
/// multiply the identity, as this pass always has: results stay
/// bit-identical to earlier versions.
#[inline]
fn world_at(link: u32, local: Affine3A, parent: impl FnOnce(usize) -> Affine3A) -> Affine3A {
    match link {
        ROOT => Affine3A::IDENTITY * local,
        TRAPPED => local,
        p => parent(p as usize) * local,
    }
}
