//! The parts an object is built of, for settings made on the object itself.
//!
//! Many ready-made objects are a root entity with the pieces that draw and
//! collide as its children: a blockout platform's "Deck", a coin's "Disc",
//! a checkpoint's pad, pole and flag. A beginner treats such an object as
//! one thing (a Roblox *Part*): makes it see-through, recolours it, lets
//! the player walk through it. These functions find which entities such a
//! setting acts on, so script bindings and the editor's inspector agree:
//!
//! * the entity itself when it has the component;
//! * for a blockout piece, its generated parts (children tagged
//!   [`BLOCKOUT_PART_TAG`]) that have it, not objects parented to it later;
//! * otherwise its descendants that have it, without crossing into a
//!   separate object: a descendant with its own rigid body or script is
//!   one, and so is everything below it.
//!
//! The order is the hierarchy's (depth first, siblings in order), so "the
//! first part" a getter reads is stable.

use crate::blockout::{BLOCKOUT_PART_TAG, Blockout};
use crate::components::{Collider, MeshRenderer, RigidBody, Script, Tags};
use crate::id::EntityId;
use crate::world::World;

/// The entities whose [`MeshRenderer`] a look setting on `id` (colour,
/// visibility, transparency) acts on. Empty when neither `id` nor its parts
/// draw anything.
pub fn mesh_parts(world: &World, id: EntityId) -> Vec<EntityId> {
    parts_with(world, id, |w, e| w.has::<MeshRenderer>(e))
}

/// The entities whose [`Collider`] a collision setting on `id` (solid,
/// collision layers and mask) acts on. Empty when neither `id` nor its
/// parts collide.
pub fn collider_parts(world: &World, id: EntityId) -> Vec<EntityId> {
    parts_with(world, id, |w, e| w.has::<Collider>(e))
}

/// Whether `id` is built of parts that carry what it lacks itself: it has
/// no mesh renderer or no collider, and some part has one.
pub fn acts_through_parts(world: &World, id: EntityId) -> bool {
    let through = |parts: Vec<EntityId>| parts.first().is_some_and(|&p| p != id);
    through(mesh_parts(world, id)) || through(collider_parts(world, id))
}

/// A short description of the first part of `id` that draws or collides,
/// for error messages: `"Deck" (#93)`. `None` when that is `id` itself or
/// there is none.
pub fn describe_first(world: &World, id: EntityId) -> Option<String> {
    let first = *parts_with(world, id, |w, e| {
        w.has::<MeshRenderer>(e) || w.has::<Collider>(e)
    })
    .first()?;
    (first != id).then(|| format!("\"{}\" (#{})", world.name(first), first.0))
}

fn parts_with(
    world: &World,
    id: EntityId,
    has: impl Fn(&World, EntityId) -> bool,
) -> Vec<EntityId> {
    if !world.contains(id) {
        return Vec::new();
    }
    if has(world, id) {
        return vec![id];
    }
    let mut out = Vec::new();
    if world.has::<Blockout>(id) {
        for c in world.children_ordered(id) {
            let generated = world
                .get::<Tags>(c)
                .is_some_and(|t| t.contains(BLOCKOUT_PART_TAG));
            if generated && has(world, c) {
                out.push(c);
            }
        }
        return out;
    }
    let mut stack: Vec<EntityId> = world.children_ordered(id).into_iter().rev().collect();
    while let Some(e) = stack.pop() {
        if world.has::<RigidBody>(e) || world.has::<Script>(e) {
            continue;
        }
        if has(world, e) {
            out.push(e);
        }
        stack.extend(world.children_ordered(e).into_iter().rev());
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::blockout::BlockoutShape;
    use crate::components::Transform;

    fn child(w: &mut World, parent: EntityId, name: &str) -> EntityId {
        let e = w.spawn_named(name);
        w.insert(e, Transform::default()).unwrap();
        w.set_parent(e, Some(parent)).unwrap();
        e
    }

    #[test]
    fn own_component_wins() {
        let mut w = World::new();
        let root = w.spawn_named("Cube");
        w.insert(root, MeshRenderer::default()).unwrap();
        let c = child(&mut w, root, "Child");
        w.insert(c, MeshRenderer::default()).unwrap();
        assert_eq!(mesh_parts(&w, root), vec![root]);
        assert!(!acts_through_parts(&w, root));
    }

    #[test]
    fn blockout_uses_generated_parts_only() {
        let mut w = World::new();
        let root = w.spawn_named("Platform");
        w.insert(root, Blockout::new(BlockoutShape::DEFAULT_WALL))
            .unwrap();
        w.insert(root, RigidBody::default()).unwrap();
        let deck = child(&mut w, root, "Deck");
        w.insert(deck, MeshRenderer::default()).unwrap();
        w.insert(deck, Collider::default()).unwrap();
        w.insert(deck, Tags(vec![BLOCKOUT_PART_TAG.into()]))
            .unwrap();
        // A crate a designer put on the platform is its own object.
        let prop = child(&mut w, root, "Crate");
        w.insert(prop, MeshRenderer::default()).unwrap();
        assert_eq!(mesh_parts(&w, root), vec![deck]);
        assert_eq!(collider_parts(&w, root), vec![deck]);
        assert!(acts_through_parts(&w, root));
        assert_eq!(
            describe_first(&w, root).unwrap(),
            format!("\"Deck\" (#{})", deck.0)
        );
    }

    #[test]
    fn group_stops_at_separate_objects() {
        let mut w = World::new();
        let root = w.spawn_named("Checkpoint");
        let pad = child(&mut w, root, "Pad");
        w.insert(pad, MeshRenderer::default()).unwrap();
        let pole = child(&mut w, root, "Pole");
        let flag = child(&mut w, pole, "Flag");
        w.insert(flag, MeshRenderer::default()).unwrap();
        let enemy = child(&mut w, root, "Enemy");
        w.insert(enemy, MeshRenderer::default()).unwrap();
        w.insert(enemy, RigidBody::default()).unwrap();
        let scripted = child(&mut w, root, "Sign");
        w.insert(scripted, Script::new("scripts/sign.spk")).unwrap();
        let under = child(&mut w, scripted, "Board");
        w.insert(under, MeshRenderer::default()).unwrap();
        assert_eq!(mesh_parts(&w, root), vec![pad, flag]);
        assert!(collider_parts(&w, root).is_empty());
        assert!(mesh_parts(&w, EntityId(9999)).is_empty());
    }
}
