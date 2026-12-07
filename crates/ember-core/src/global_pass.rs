//! The full pass of [`World::update_global_transforms`](crate::World::update_global_transforms):
//! every [`GlobalTransform`] recomputed from the hierarchy at once.
//!
//! It runs when much of the world moved since the last update, which a
//! crowd of animated characters does every frame (5000 skinned foxes are
//! 140,000 entities, nearly all of them bones). The hierarchy rarely changes
//! between those frames, so the pass keeps its flat layout from one frame to
//! the next: the entities in ECS order, each one's parent slot and an order
//! in which parents come before their children. A frame then re-reads the
//! local transforms, checks in the same sweep that the entities and their
//! parents are still the ones it laid out, and multiplies down the stored
//! order; the layout (an id lookup per parent and a walk for cycles) is
//! only rebuilt when something was spawned, despawned, re-parented or moved
//! to another archetype. Its buffers are kept as well: allocating them anew
//! made every frame touch fresh memory (20 MB at 140,000 entities), which
//! cost more than the arithmetic.

use glam::Affine3A;
use hecs::Entity;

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

/// Layout and buffers of the full transform pass (see the module docs).
#[derive(Debug, Default)]
pub(crate) struct GlobalPass {
    /// Entities with a [`Uid`], in the ECS's iteration order (slot order).
    entities: Vec<Entity>,
    /// Their ids.
    ids: Vec<EntityId>,
    /// Their parent links, as the [`Parent`] components say.
    parents: Vec<Option<EntityId>>,
    /// Their local transforms this frame.
    locals: Vec<Affine3A>,
    /// Their world transforms this frame.
    worlds: Vec<Affine3A>,
    /// Each slot's parent slot, [`ROOT`] or [`TRAPPED`].
    links: Vec<u32>,
    /// Every slot once, parents before their children.
    order: Vec<u32>,
    /// ECS entity index -> slot, or [`NO_SLOT`].
    slot_of: Vec<u32>,
    /// `links`, `order` and `slot_of` describe `entities` and `parents`.
    laid_out: bool,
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
    /// without one get it inserted. `index` maps ids to ECS entities.
    pub(crate) fn run(&mut self, ecs: &mut hecs::World, index: &IdMap<Entity>) {
        let unchanged = self.gather(ecs);
        if !(unchanged && self.laid_out) {
            self.lay_out(index);
        }
        self.compute();
        self.write(ecs);
    }

    /// Reads every entity's local transform into its slot; returns whether
    /// the entities and their parent links are the ones laid out last time.
    fn gather(&mut self, ecs: &hecs::World) -> bool {
        let mut unchanged = true;
        let mut n = 0;
        for (e, uid, t, p) in ecs
            .query::<(Entity, &Uid, Option<&Transform>, Option<&Parent>)>()
            .iter()
        {
            let local = t.map_or(Affine3A::IDENTITY, Transform::to_affine);
            let parent = p.map(|p| p.0);
            if n < self.entities.len() {
                if self.entities[n] != e || self.ids[n] != uid.0 || self.parents[n] != parent {
                    unchanged = false;
                    self.entities[n] = e;
                    self.ids[n] = uid.0;
                    self.parents[n] = parent;
                }
                self.locals[n] = local;
            } else {
                unchanged = false;
                self.entities.push(e);
                self.ids.push(uid.0);
                self.parents.push(parent);
                self.locals.push(local);
            }
            n += 1;
        }
        if n != self.entities.len() {
            unchanged = false;
            self.entities.truncate(n);
            self.ids.truncate(n);
            self.parents.truncate(n);
            self.locals.truncate(n);
        }
        unchanged
    }

    fn slot(&self, e: Entity) -> Option<usize> {
        match self.slot_of.get(e.id() as usize) {
            Some(&i) if i != NO_SLOT => Some(i as usize),
            _ => None,
        }
    }

    /// Builds `slot_of`, `links` and `order` for the gathered entities.
    fn lay_out(&mut self, index: &IdMap<Entity>) {
        const PENDING: u8 = 0;
        const VISITING: u8 = 1;
        const DONE: u8 = 2;
        const CYCLE: u8 = 3;
        self.layouts += 1;
        // Slots are found by the ECS entity's dense index rather than
        // through a map of ids: only children look their parent up in
        // `index`.
        let span = self
            .entities
            .iter()
            .map(|e| e.id() as usize + 1)
            .max()
            .unwrap_or(0);
        self.slot_of.clear();
        self.slot_of.resize(span, NO_SLOT);
        for (i, e) in self.entities.iter().enumerate() {
            self.slot_of[e.id() as usize] = i as u32;
        }
        // A parent that does not exist makes the entity a root.
        let links: Vec<u32> = self
            .parents
            .iter()
            .map(|p| {
                p.and_then(|p| index.get(&p).copied())
                    .and_then(|e| self.slot(e))
                    .map_or(ROOT, |s| s as u32)
            })
            .collect();
        self.links = links;

        let mut state = vec![PENDING; self.entities.len()];
        let mut chain: Vec<usize> = Vec::new();
        self.order.clear();
        for start in 0..self.entities.len() {
            if state[start] != PENDING {
                continue;
            }
            chain.clear();
            let mut cur = start;
            // Whether the walk reached a root or a laid-out ancestor (and not
            // a cycle).
            let rooted = loop {
                match state[cur] {
                    DONE => break true,
                    VISITING | CYCLE => break false,
                    _ => {}
                }
                state[cur] = VISITING;
                chain.push(cur);
                match self.links[cur] {
                    ROOT => break true,
                    p => cur = p as usize,
                }
            };
            if rooted {
                for &i in chain.iter().rev() {
                    state[i] = DONE;
                    self.order.push(i as u32);
                }
            } else {
                for &i in &chain {
                    log::warn!(
                        "entity {} is part of (or below) a parent cycle; treating it as a root",
                        self.ids[i]
                    );
                    state[i] = CYCLE;
                    self.links[i] = TRAPPED;
                    self.order.push(i as u32);
                }
            }
        }
        self.laid_out = true;
    }

    /// World transforms from the local ones, parents first.
    fn compute(&mut self) {
        self.worlds.resize(self.entities.len(), Affine3A::IDENTITY);
        for &i in &self.order {
            let i = i as usize;
            let local = self.locals[i];
            // Roots multiply the identity, as this pass always has: results
            // stay bit-identical to earlier versions.
            self.worlds[i] = match self.links[i] {
                ROOT => Affine3A::IDENTITY * local,
                TRAPPED => local,
                p => self.worlds[p as usize] * local,
            };
        }
    }

    /// Stores the world transforms. The query visits the same archetypes in
    /// the same order as the gathering one, so entity `n` is normally slot
    /// `n`; anything else is looked up.
    fn write(&self, ecs: &mut hecs::World) {
        let mut missing = Vec::new();
        for (n, (e, _, g)) in ecs
            .query_mut::<(Entity, &Uid, Option<&mut GlobalTransform>)>()
            .into_iter()
            .enumerate()
        {
            let slot = if self.entities.get(n) == Some(&e) {
                Some(n)
            } else {
                self.slot(e)
            };
            let Some(i) = slot else {
                continue;
            };
            match g {
                Some(g) => g.0 = self.worlds[i],
                None => missing.push((e, self.worlds[i])),
            }
        }
        for (e, m) in missing {
            let _ = ecs.insert_one(e, GlobalTransform(m));
        }
    }
}
