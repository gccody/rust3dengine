//! The IK pass: solves the [`TwoBoneIk`], [`LookAtIk`] and [`FootIk`] components on the
//! animated skeleton every frame.
//!
//! **Order.** [`update`] runs in play mode right after [`crate::animation::update`] wrote the
//! frame's poses and before `on_late_update` (see `Simulation`'s animation step), like
//! Unity's `OnAnimatorIK` and Animation Rigging: IK adjusts the animation instead of being
//! overwritten by it, and a script's late update still has the last word. Feet go first
//! (they may lower the hips the arms hang from), then two-bone chains, then look-ats (a
//! head turns after the body settled), each kind in ascending entity id. Inactive entities
//! are skipped.
//!
//! **Poses.** Bones are entities whose local [`Transform`]s the animators just wrote, while
//! the cached global transforms are still last frame's. The pass therefore reads world
//! poses with [`World::compute_global_transform`] (from the current local transforms) and
//! writes back local rotations (`parent⁻¹ · world`), bone by bone, so every solve sees the
//! result of the previous one. The math is in [`ember_animation::ik`].
//!
//! **Feet.** A foot's ray starts `ray_height` above the animated foot and reaches
//! `ray_depth` below it, ignoring the character's own body. The foot moves by the height of
//! the ground under it relative to the character's origin (the entity with the
//! [`Animator`], whose floor the animation was made on), so a lifted foot stays lifted by
//! the same amount over a step. Offsets and the hips' drop follow the ground at `speed`
//! (state kept per entity in [`IkSystem`]), so walking up stairs does not pop. Without a
//! physics world (headless tools) feet stay animated.

use std::collections::{BTreeMap, BTreeSet};

use ember_animation::ik::{aim_rotation, ground_alignment, limit_direction, solve_two_bone};
use ember_core::glam::{Quat, Vec3};
use ember_core::{
    Animator, CharacterController, Collider, EntityId, FootIk, LookAtIk, RigidBody, Transform,
    TwoBoneIk, World, world::Uid,
};
use ember_physics::{Physics, QueryOptions};

use crate::log::EngineLog;

/// Source name of IK messages in the engine log.
const LOG_SOURCE: &str = "ik";

/// Per-entity state of the IK pass that outlives a frame (smoothed foot and hip offsets,
/// rigs already reported as broken).
#[derive(Debug, Default)]
pub struct IkSystem {
    /// Smoothed ground offset of each foot (m).
    feet: BTreeMap<EntityId, f32>,
    /// Smoothed drop of each pelvis (m, ≤ 0).
    pelvises: BTreeMap<EntityId, f32>,
    /// Whether each foot found ground under it last frame.
    grounded: BTreeMap<EntityId, bool>,
    /// Entities whose broken setup was logged (logged once).
    warned: BTreeSet<EntityId>,
    /// The local transform of every bone the last frame's pass moved, before and after it
    /// did (see [`IkSystem::restore`]).
    written: BTreeMap<EntityId, (Transform, Transform)>,
}

impl IkSystem {
    /// Whether the [`FootIk`] on `id` found ground under the foot in the last frame.
    #[must_use]
    pub fn is_grounded(&self, id: EntityId) -> bool {
        self.grounded.get(&id).copied().unwrap_or(false)
    }

    /// Puts back the animated pose of the bones the last pass moved that nothing wrote
    /// since: bones no clip animates would otherwise keep the IK's result after its weight
    /// drops (a head that stays turned once its target is gone). A bone an animator or a
    /// script wrote since keeps that value.
    fn restore(&mut self, world: &World) {
        for (id, (before, after)) in std::mem::take(&mut self.written) {
            if let Some(mut t) = world.get_mut::<Transform>(id)
                && *t == after
            {
                *t = before;
            }
        }
    }

    /// Forgets the state of entities that no longer exist or lost their foot IK.
    fn prune(&mut self, world: &World) {
        self.feet.retain(|id, _| world.has::<FootIk>(*id));
        self.grounded.retain(|id, _| world.has::<FootIk>(*id));
        self.pelvises.retain(|id, _| world.contains(*id));
        self.warned.retain(|id| world.contains(*id));
    }
}

/// The local transforms of the bones this frame's pass moved, before it did.
type Pre = BTreeMap<EntityId, Transform>;

/// Notes `id`'s local transform before the pass first moves it.
fn remember(world: &World, pre: &mut Pre, id: EntityId) {
    if !pre.contains_key(&id)
        && let Some(t) = world.get::<Transform>(id)
    {
        pre.insert(id, *t);
    }
}

/// World position and rotation of `id` from the current local transforms.
fn pose(world: &World, id: EntityId) -> (Vec3, Quat) {
    let t = world.compute_global_transform(id).to_transform();
    (t.translation, t.rotation)
}

/// Sets the world rotation of `id` by writing its local rotation.
fn set_world_rotation(world: &World, pre: &mut Pre, id: EntityId, rotation: Quat) {
    let parent = world
        .parent(id)
        .map_or(Quat::IDENTITY, |p| pose(world, p).1);
    let local = (parent.inverse() * rotation).normalize();
    if !local.is_finite() {
        return;
    }
    remember(world, pre, id);
    if let Some(mut t) = world.get_mut::<Transform>(id) {
        t.rotation = local;
    }
}

/// Moves `id` by `offset` in world space by writing its local translation.
fn move_world(world: &World, pre: &mut Pre, id: EntityId, offset: Vec3) {
    let to_local = world
        .parent(id)
        .map(|p| world.compute_global_transform(p).0.inverse());
    let local_offset = to_local.map_or(offset, |m| m.transform_vector3(offset));
    if !local_offset.is_finite() {
        return;
    }
    remember(world, pre, id);
    if let Some(mut t) = world.get_mut::<Transform>(id) {
        t.translation += local_offset;
    }
}

/// The middle and root joints of the two-bone chain ending at `tip` (its parent and
/// grandparent), if it has them.
#[must_use]
pub fn two_bone_chain(world: &World, tip: EntityId) -> Option<(EntityId, EntityId)> {
    let mid = world.parent(tip)?;
    let root = world.parent(mid)?;
    Some((mid, root))
}

/// The bones a [`LookAtIk`] on `id` turns, top-most first (ending with `id`): up to `chain`
/// of `id` and its ancestors.
#[must_use]
pub fn look_at_chain(world: &World, id: EntityId, chain: u32) -> Vec<EntityId> {
    let mut bones = vec![id];
    while bones.len() < chain as usize {
        match bones.last().and_then(|&b| world.parent(b)) {
            Some(p) => bones.push(p),
            None => break,
        }
    }
    bones.reverse();
    bones
}

/// The world position an IK component aims at: its target entity, else its position.
fn target_of(world: &World, target: EntityId, position: Option<Vec3>) -> Option<Vec3> {
    if target.is_valid() && world.contains(target) {
        return Some(pose(world, target).0);
    }
    position.filter(|p| p.is_finite())
}

/// The character a foot belongs to: its nearest ancestor with an [`Animator`] (the floor
/// of its animation), else its top-most ancestor.
fn character_of(world: &World, id: EntityId) -> EntityId {
    let mut cursor = world.parent(id);
    let mut top = id;
    while let Some(p) = cursor {
        if world.has::<Animator>(p) {
            return p;
        }
        top = p;
        cursor = world.parent(p);
    }
    top
}

/// The body a foot's ray ignores: the nearest of the foot and its ancestors with a collider,
/// rigid body or character controller.
fn body_of(world: &World, id: EntityId) -> Option<EntityId> {
    let mut cursor = Some(id);
    while let Some(e) = cursor {
        if world.has::<Collider>(e)
            || world.has::<RigidBody>(e)
            || world.has::<CharacterController>(e)
        {
            return Some(e);
        }
        cursor = world.parent(e);
    }
    None
}

/// Entities with component `T`, active, in ascending id.
fn active_with<T: hecs::Component>(world: &World) -> Vec<EntityId> {
    let mut ids: Vec<EntityId> = world
        .ecs()
        .query::<(&Uid, &T)>()
        .iter()
        .map(|(u, _)| u.0)
        .collect();
    ids.sort_unstable();
    ids.retain(|&id| world.is_active(id));
    ids
}

/// Logs a broken setup once per entity.
fn warn_once(system: &mut IkSystem, log: &mut EngineLog, world: &World, id: EntityId, what: &str) {
    if system.warned.insert(id) {
        log.warn(
            LOG_SOURCE,
            format!(
                "{} (entity {id}): {what} needs a parent and a grandparent bone (put it on a hand or foot)",
                world.name(id)
            ),
        );
    }
}

/// Bends the chain ending at `tip` so it reaches `target` (see [`solve_two_bone`]).
fn reach(
    world: &World,
    pre: &mut Pre,
    tip: EntityId,
    (mid, root): (EntityId, EntityId),
    target: Vec3,
    pole: Option<Vec3>,
    weight: f32,
) {
    let (a, ra) = pose(world, root);
    let (b, rb) = pose(world, mid);
    let (c, _) = pose(world, tip);
    let s = solve_two_bone(a, b, c, target, pole, weight);
    set_world_rotation(world, pre, root, s.root * ra);
    set_world_rotation(world, pre, mid, s.root * s.mid * rb);
}

/// One foot's plan for this frame.
struct Foot {
    id: EntityId,
    chain: (EntityId, EntityId),
    /// Animated world position (before the hips moved).
    animated: Vec3,
    /// Smoothed ground offset (m).
    offset: f32,
    normal: Vec3,
    ik: FootIk,
}

/// Plants the feet: ground offsets, then the hips, then the legs.
fn feet(
    world: &World,
    pre: &mut Pre,
    physics: Option<&Physics>,
    system: &mut IkSystem,
    log: &mut EngineLog,
    dt: f32,
) {
    let mut plans = Vec::new();
    for id in active_with::<FootIk>(world) {
        let Some(ik) = world.get::<FootIk>(id).map(|f| *f) else {
            continue;
        };
        let Some(chain) = two_bone_chain(world, id) else {
            warn_once(system, log, world, id, "Foot IK");
            continue;
        };
        let animated = pose(world, id).0;
        let floor = pose(world, character_of(world, id)).0.y;
        let (height, depth) = ik.ray_clamped();
        let hit = physics.and_then(|p| {
            p.raycast_with(
                animated + Vec3::Y * height,
                Vec3::NEG_Y,
                height + depth,
                &QueryOptions {
                    mask: ik.layers,
                    exclude: body_of(world, id),
                    include_sensors: false,
                },
            )
        });
        system.grounded.insert(id, hit.is_some());
        let goal = hit.map_or(0.0, |h| (h.point.y - floor).clamp(-depth, height));
        let previous = system.feet.get(&id).copied().unwrap_or(goal);
        let offset = previous + (goal - previous) * ik.follow(dt);
        system.feet.insert(id, offset);
        plans.push(Foot {
            id,
            chain,
            animated,
            offset,
            normal: hit.map_or(Vec3::Y, |h| h.normal),
            ik,
        });
    }
    // The hips drop by the lowest foot's offset (never rise: legs cannot stretch).
    let mut drops: BTreeMap<EntityId, (f32, f32)> = BTreeMap::new();
    for f in &plans {
        if f.ik.pelvis.is_valid() && world.contains(f.ik.pelvis) {
            let w = f.ik.weight_clamped();
            let e = drops.entry(f.ik.pelvis).or_insert((0.0, 0.0));
            e.0 = e.0.min(f.offset.min(0.0) * w);
            e.1 = e.1.max(f.ik.follow(dt));
        }
    }
    for (&pelvis, &(drop, follow)) in &drops {
        let previous = system.pelvises.get(&pelvis).copied().unwrap_or(drop);
        let smoothed = previous + (drop - previous) * follow;
        system.pelvises.insert(pelvis, smoothed);
        move_world(world, pre, pelvis, Vec3::Y * smoothed);
    }
    for f in plans {
        let w = f.ik.weight_clamped();
        if w <= 0.0 {
            continue;
        }
        reach(
            world,
            pre,
            f.id,
            f.chain,
            f.animated + Vec3::Y * f.offset,
            None,
            w,
        );
        if f.ik.align_to_ground {
            let tilt = ground_alignment(Vec3::Y, f.normal, f.ik.max_slope_radians(), w);
            let (_, rot) = pose(world, f.id);
            set_world_rotation(world, pre, f.id, tilt * rot);
        }
    }
}

/// Solves the two-bone chains.
fn two_bones(world: &World, pre: &mut Pre, system: &mut IkSystem, log: &mut EngineLog) {
    for id in active_with::<TwoBoneIk>(world) {
        let Some(ik) = world.get::<TwoBoneIk>(id).map(|t| *t) else {
            continue;
        };
        let weight = ik.weight_clamped();
        let Some(target) = target_of(world, ik.target, ik.target_position) else {
            continue;
        };
        if weight <= 0.0 {
            continue;
        }
        let Some(chain) = two_bone_chain(world, id) else {
            warn_once(system, log, world, id, "Two Bone IK");
            continue;
        };
        let pole = (ik.pole.is_valid() && world.contains(ik.pole)).then(|| pose(world, ik.pole).0);
        reach(world, pre, id, chain, target, pole, weight);
        if ik.match_target_rotation && ik.target.is_valid() && world.contains(ik.target) {
            let (_, want) = pose(world, ik.target);
            let (_, now) = pose(world, id);
            set_world_rotation(world, pre, id, now.slerp(want, weight));
        }
    }
}

/// Turns the look-at bones.
fn look_ats(world: &World, pre: &mut Pre) {
    for id in active_with::<LookAtIk>(world) {
        let Some(ik) = world.get::<LookAtIk>(id).map(|l| *l) else {
            continue;
        };
        let weight = ik.weight_clamped();
        let Some(target) = target_of(world, ik.target, ik.target_position) else {
            continue;
        };
        if weight <= 0.0 {
            continue;
        }
        let axis = ik.aim_axis.vector();
        let (p, r) = pose(world, id);
        let animated = r * axis;
        let limited = limit_direction(animated, target - p, ik.max_angle_radians());
        let desired = aim_rotation(animated, limited, weight) * animated;
        let bones = look_at_chain(world, id, ik.chain_clamped());
        let n = bones.len();
        for (k, &bone) in bones.iter().enumerate() {
            let (_, r) = pose(world, id);
            let share = 1.0 / (n - k) as f32;
            let turn = aim_rotation(r * axis, desired, share);
            let (_, rb) = pose(world, bone);
            set_world_rotation(world, pre, bone, turn * rb);
        }
    }
}

/// Solves every IK component of `world` for this frame (see the module docs). `dt` drives
/// the feet's smoothing; `physics` finds the ground under them.
pub fn update(
    world: &World,
    physics: Option<&Physics>,
    system: &mut IkSystem,
    log: &mut EngineLog,
    dt: f32,
) {
    let _scope = ember_core::profiler::scope("animation: ik");
    system.restore(world);
    system.prune(world);
    let mut pre = Pre::new();
    feet(world, &mut pre, physics, system, log, dt);
    two_bones(world, &mut pre, system, log);
    look_ats(world, &mut pre);
    for (id, before) in pre {
        if let Some(after) = world.get::<Transform>(id).map(|t| *t) {
            system.written.insert(id, (before, after));
        }
    }
}

#[cfg(test)]
mod tests {
    use ember_core::{Collider, ColliderShape};

    use super::*;

    /// Shoulder at (0, 2, 0) → elbow 1 m below (bent forward a little) → hand 1 m below.
    fn arm(w: &mut World) -> (EntityId, EntityId, EntityId) {
        let shoulder = w.spawn_named("Shoulder");
        w.insert(
            shoulder,
            Transform::from_translation(Vec3::new(0.0, 2.0, 0.0)),
        )
        .unwrap();
        let elbow = w.spawn_named("Elbow");
        w.insert(
            elbow,
            Transform::from_translation(Vec3::new(0.0, -1.0, 0.1)),
        )
        .unwrap();
        w.set_parent(elbow, Some(shoulder)).unwrap();
        let hand = w.spawn_named("Hand");
        w.insert(
            hand,
            Transform::from_translation(Vec3::new(0.0, -1.0, -0.1)),
        )
        .unwrap();
        w.set_parent(hand, Some(elbow)).unwrap();
        (shoulder, elbow, hand)
    }

    fn run(w: &World, physics: Option<&Physics>, sys: &mut IkSystem) -> EngineLog {
        let mut log = EngineLog::default();
        update(w, physics, sys, &mut log, 1.0 / 60.0);
        log
    }

    #[test]
    fn a_hand_reaches_its_target_entity_or_position_and_turns_to_the_pole() {
        let mut w = World::new();
        let (_, elbow, hand) = arm(&mut w);
        let goal = w.spawn_named("Goal");
        w.insert(goal, Transform::from_translation(Vec3::new(0.8, 1.6, 0.6)))
            .unwrap();
        w.insert(
            hand,
            TwoBoneIk {
                target: goal,
                ..TwoBoneIk::default()
            },
        )
        .unwrap();
        let mut sys = IkSystem::default();
        run(&w, None, &mut sys);
        let tip = pose(&w, hand).0;
        assert!(tip.distance(Vec3::new(0.8, 1.6, 0.6)) < 1e-3, "{tip}");
        // A position when there is no entity; a pole to the side.
        let pole = w.spawn_named("Pole");
        w.insert(pole, Transform::from_translation(Vec3::new(-3.0, 1.5, 0.0)))
            .unwrap();
        w.insert(
            hand,
            TwoBoneIk {
                target_position: Some(Vec3::new(0.0, 1.0, 0.8)),
                pole,
                ..TwoBoneIk::default()
            },
        )
        .unwrap();
        run(&w, None, &mut sys);
        assert!(pose(&w, hand).0.distance(Vec3::new(0.0, 1.0, 0.8)) < 1e-3);
        assert!(pose(&w, elbow).0.x < -0.3, "elbow towards the pole");
        // Weight 0, no target, or inactive: untouched.
        // The arm's own pose comes back once IK lets go (nothing animates it here).
        let before = Transform::from_translation(Vec3::new(0.0, -1.0, 0.1));
        w.insert(
            hand,
            TwoBoneIk {
                target_position: Some(Vec3::new(2.0, 2.0, 2.0)),
                weight: 0.0,
                ..TwoBoneIk::default()
            },
        )
        .unwrap();
        run(&w, None, &mut sys);
        w.insert(hand, TwoBoneIk::default()).unwrap();
        run(&w, None, &mut sys);
        assert_eq!(*w.get::<Transform>(elbow).unwrap(), before);
    }

    #[test]
    fn a_chain_without_bones_above_is_reported_once() {
        let mut w = World::new();
        let lone = w.spawn_named("Lone");
        w.insert(lone, Transform::default()).unwrap();
        w.insert(
            lone,
            TwoBoneIk {
                target_position: Some(Vec3::ONE),
                ..TwoBoneIk::default()
            },
        )
        .unwrap();
        let mut sys = IkSystem::default();
        let log = run(&w, None, &mut sys);
        let text: Vec<String> = log.entries().map(|e| e.message.clone()).collect();
        assert!(text.iter().any(|m| m.contains("Lone")), "{text:?}");
        assert_eq!(run(&w, None, &mut sys).entries().count(), 0, "once");
    }

    #[test]
    fn a_head_looks_within_its_limit_and_shares_the_turn() {
        let mut w = World::new();
        let chest = w.spawn_named("Chest");
        w.insert(chest, Transform::from_translation(Vec3::new(0.0, 1.4, 0.0)))
            .unwrap();
        let head = w.spawn_named("Head");
        w.insert(head, Transform::from_translation(Vec3::new(0.0, 0.3, 0.0)))
            .unwrap();
        w.set_parent(head, Some(chest)).unwrap();
        let far_right = Vec3::new(100.0, 1.7, 0.0);
        w.insert(
            head,
            LookAtIk {
                target_position: Some(far_right),
                max_angle: 180.0,
                chain: 2,
                ..LookAtIk::default()
            },
        )
        .unwrap();
        let mut sys = IkSystem::default();
        run(&w, None, &mut sys);
        let aim = pose(&w, head).1 * Vec3::Z;
        assert!(aim.dot(Vec3::X) > 0.999, "looks at it: {aim}");
        let chest_aim = pose(&w, chest).1 * Vec3::Z;
        let half = chest_aim.angle_between(Vec3::Z);
        assert!(
            (half - 45f32.to_radians()).abs() < 0.05,
            "chest half: {half}"
        );
        // A 30° limit, fresh pose.
        w.insert(chest, Transform::from_translation(Vec3::new(0.0, 1.4, 0.0)))
            .unwrap();
        w.insert(head, Transform::from_translation(Vec3::new(0.0, 0.3, 0.0)))
            .unwrap();
        w.insert(
            head,
            LookAtIk {
                target_position: Some(far_right),
                max_angle: 30.0,
                ..LookAtIk::default()
            },
        )
        .unwrap();
        run(&w, None, &mut sys);
        let aim = pose(&w, head).1 * Vec3::Z;
        assert!((aim.angle_between(Vec3::Z) - 30f32.to_radians()).abs() < 1e-3);
        assert_eq!(look_at_chain(&w, head, 5), vec![chest, head]);
    }

    #[test]
    fn feet_step_onto_ground_and_the_hips_drop_for_the_lower_one() {
        let mut w = World::new();
        // A character standing at y = 0: hips 2 m up, two legs.
        let character = w.spawn_named("Character");
        w.insert(character, Transform::default()).unwrap();
        w.insert(character, Animator::default()).unwrap();
        let hips = w.spawn_named("Hips");
        w.insert(hips, Transform::from_translation(Vec3::new(0.0, 2.0, 0.0)))
            .unwrap();
        w.set_parent(hips, Some(character)).unwrap();
        let mut leg = |x: f32, name: &str| {
            let (thigh, _, foot) = arm(&mut w);
            w.insert(thigh, Transform::from_translation(Vec3::new(x, 0.0, 0.0)))
                .unwrap();
            w.set_parent(thigh, Some(hips)).unwrap();
            w.insert(foot, ember_core::Name(name.into())).unwrap();
            w.insert(
                foot,
                FootIk {
                    pelvis: hips,
                    speed: 0.0,
                    ..FootIk::default()
                },
            )
            .unwrap();
            foot
        };
        let left = leg(-0.5, "Left");
        let right = leg(0.5, "Right");
        // A step 0.3 m high under the left foot, a dip 0.2 m deep under the right one.
        let mut ground = |x: f32, top: f32| {
            let g = w.spawn_named("Ground");
            w.insert(g, Transform::from_translation(Vec3::new(x, top - 0.5, 0.0)))
                .unwrap();
            w.insert(
                g,
                Collider {
                    shape: ColliderShape::Box {
                        half_extents: Vec3::new(0.4, 0.5, 1.0),
                    },
                    ..Collider::default()
                },
            )
            .unwrap();
        };
        ground(-0.5, 0.3);
        ground(0.5, -0.2);
        w.update_global_transforms();
        let mut physics = Physics::new(Vec3::new(0.0, -9.81, 0.0));
        physics.sync_from_world(&w);
        let mut sys = IkSystem::default();
        run(&w, Some(&physics), &mut sys);
        assert!(sys.is_grounded(left) && sys.is_grounded(right));
        assert!((pose(&w, hips).0.y - 1.8).abs() < 1e-3, "hips drop 0.2 m");
        assert!(
            (pose(&w, left).0.y - 0.3).abs() < 1e-3,
            "{}",
            pose(&w, left).0
        );
        assert!(
            (pose(&w, right).0.y + 0.2).abs() < 1e-3,
            "{}",
            pose(&w, right).0
        );
        // Next frame the hips start from their animated height again: no sinking.
        run(&w, Some(&physics), &mut sys);
        assert!(
            (pose(&w, hips).0.y - 1.8).abs() < 1e-3,
            "{}",
            pose(&w, hips).0
        );
        // A bone something else wrote keeps that value.
        let thigh = w.parent(w.parent(left).unwrap()).unwrap();
        let mut moved = *w.get::<Transform>(thigh).unwrap();
        moved.rotation = Quat::from_rotation_z(0.3);
        w.insert(thigh, moved).unwrap();
        w.insert(
            left,
            FootIk {
                weight: 0.0,
                ..FootIk::default()
            },
        )
        .unwrap();
        run(&w, Some(&physics), &mut sys);
        assert_eq!(w.get::<Transform>(thigh).unwrap().rotation, moved.rotation);
        // Off the ground: animated pose.
        let mut empty = Physics::new(Vec3::new(0.0, -9.81, 0.0));
        empty.sync_from_world(&World::new());
        let mut w2 = World::new();
        let (_, _, foot) = arm(&mut w2);
        w2.insert(foot, FootIk::default()).unwrap();
        let before = pose(&w2, foot).0;
        let mut sys = IkSystem::default();
        run(&w2, Some(&empty), &mut sys);
        assert!(!sys.is_grounded(foot));
        assert!(pose(&w2, foot).0.distance(before) < 1e-4);
    }
}
