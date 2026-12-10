// Modified for Ember: see third_party/README.md.
//! Narrow-phase regression tests (collider re-parenting interactions).

#[allow(unused_imports)]
use crate::alloc_prelude::*;
use crate::math::Vector;
use crate::prelude::{
    CCDSolver, ColliderBuilder, DefaultBroadPhase, IntegrationParameters, PhysicsPipeline,
    RigidBodyBuilder,
};
use std::println;

use super::*;

use crate::dynamics::{ImpulseJointSet, MultibodyJointSet, SoftBodySet};

/// Test for https://github.com/dimforge/rapier/issues/734.
#[test]
pub fn collider_set_parent_depenetration() {
    // This tests the scenario:
    // 1. Body A has two colliders attached (and overlapping), Body B has none.
    // 2. One of the colliders from Body A gets re-parented to Body B.
    //    -> Collision is properly detected between the colliders of A and B.
    let mut rigid_body_set = RigidBodySet::new();
    let mut collider_set = ColliderSet::new();

    /* Create the ground. */
    let collider = ColliderBuilder::ball(0.5);

    /* Create body 1, which will contain both colliders at first. */
    let rigid_body_1 = RigidBodyBuilder::dynamic()
        .translation(Vector::new(0.0, 0.0, 0.0))
        .build();
    let body_1_handle = rigid_body_set.insert(rigid_body_1);

    /* Create collider 1. Parent it to rigid body 1. */
    let collider_1_handle =
        collider_set.insert_with_parent(collider.build(), body_1_handle, &mut rigid_body_set);

    /* Create collider 2. Parent it to rigid body 1. */
    let collider_2_handle =
        collider_set.insert_with_parent(collider.build(), body_1_handle, &mut rigid_body_set);

    /* Create body 2. No attached colliders yet. */
    let rigid_body_2 = RigidBodyBuilder::dynamic()
        .translation(Vector::new(0.0, 0.0, 0.0))
        .build();
    let body_2_handle = rigid_body_set.insert(rigid_body_2);

    /* Create other structures necessary for the simulation. */
    let gravity = Vector::ZERO;
    let integration_parameters = IntegrationParameters::default();
    let mut physics_pipeline = PhysicsPipeline::new();
    let mut island_manager = IslandManager::new();
    let mut broad_phase = DefaultBroadPhase::new();
    let mut narrow_phase = NarrowPhase::new();
    let mut impulse_joint_set = ImpulseJointSet::new();
    let mut multibody_joint_set = MultibodyJointSet::new();
    let mut soft_body_set = SoftBodySet::new();
    let mut ccd_solver = CCDSolver::new();
    let physics_hooks = ();
    let event_handler = ();

    physics_pipeline.step(
        gravity,
        &integration_parameters,
        &mut island_manager,
        &mut broad_phase,
        &mut narrow_phase,
        &mut rigid_body_set,
        &mut collider_set,
        &mut impulse_joint_set,
        &mut multibody_joint_set,
        &mut soft_body_set,
        &mut ccd_solver,
        &physics_hooks,
        &event_handler,
    );
    let collider_1_position = collider_set.get(collider_1_handle).unwrap().pos;
    let collider_2_position = collider_set.get(collider_2_handle).unwrap().pos;
    assert!((collider_1_position.translation - collider_2_position.translation).length() < 0.5f32);

    // Same-parent pairs are filtered out by the broad phase (issue #970), so no (empty)
    // contact pair is registered while both colliders share their parent. If one of them
    // is re-parented, the broad phase must re-generate the pair (asserted below).
    assert!(
        narrow_phase
            .contact_pair(collider_1_handle, collider_2_handle)
            .is_none_or(|pair| pair.manifolds().is_empty()),
        "No contact should be simulated between same-parent colliders."
    );
    assert!(
        narrow_phase
            .intersection_pair(collider_1_handle, collider_2_handle)
            .is_none(),
        "Interaction pair is for sensors"
    );
    /* Parent collider 2 to body 2. */
    collider_set.set_parent(collider_2_handle, Some(body_2_handle), &mut rigid_body_set);

    physics_pipeline.step(
        gravity,
        &integration_parameters,
        &mut island_manager,
        &mut broad_phase,
        &mut narrow_phase,
        &mut rigid_body_set,
        &mut collider_set,
        &mut impulse_joint_set,
        &mut multibody_joint_set,
        &mut soft_body_set,
        &mut ccd_solver,
        &physics_hooks,
        &event_handler,
    );

    let contact_pair = narrow_phase
        .contact_pair(collider_1_handle, collider_2_handle)
        .expect("The contact pair should exist.");
    assert_eq!(contact_pair.manifolds().len(), 1);
    assert!(
        narrow_phase
            .intersection_pair(collider_1_handle, collider_2_handle)
            .is_none(),
        "Interaction pair is for sensors"
    );

    /* Run the game loop, stepping the simulation once per frame. */
    for _ in 0..200 {
        physics_pipeline.step(
            gravity,
            &integration_parameters,
            &mut island_manager,
            &mut broad_phase,
            &mut narrow_phase,
            &mut rigid_body_set,
            &mut collider_set,
            &mut impulse_joint_set,
            &mut multibody_joint_set,
            &mut soft_body_set,
            &mut ccd_solver,
            &physics_hooks,
            &event_handler,
        );

        let collider_1_position = collider_set.get(collider_1_handle).unwrap().pos;
        let collider_2_position = collider_set.get(collider_2_handle).unwrap().pos;
        println!("collider 1 position: {}", collider_1_position.translation);
        println!("collider 2 position: {}", collider_2_position.translation);
    }

    let collider_1_position = collider_set.get(collider_1_handle).unwrap().pos;
    let collider_2_position = collider_set.get(collider_2_handle).unwrap().pos;
    println!("collider 2 position: {}", collider_2_position.translation);
    assert!(
        (collider_1_position.translation - collider_2_position.translation).length() >= 0.5f32,
        "colliders should no longer be penetrating."
    );
}

/// Test for https://github.com/dimforge/rapier/issues/734.
#[test]
pub fn collider_set_parent_no_self_intersection() {
    // This tests the scenario:
    // 1. Body A and Body B each have one collider attached.
    //    -> There should be a collision detected between A and B.
    // 2. The collider from Body B gets attached to Body A.
    //    -> There should no longer be any collision between A and B.
    // 3. Re-parent one of the collider from Body A to Body B again.
    //    -> There should a collision again.
    let mut rigid_body_set = RigidBodySet::new();
    let mut collider_set = ColliderSet::new();

    /* Create the ground. */
    let collider = ColliderBuilder::ball(0.5);

    /* Create body 1, which will contain collider 1. */
    let rigid_body_1 = RigidBodyBuilder::dynamic()
        .translation(Vector::new(0.0, 0.0, 0.0))
        .build();
    let body_1_handle = rigid_body_set.insert(rigid_body_1);

    /* Create collider 1. Parent it to rigid body 1. */
    let collider_1_handle =
        collider_set.insert_with_parent(collider.build(), body_1_handle, &mut rigid_body_set);

    /* Create body 2, which will contain collider 2 at first. */
    let rigid_body_2 = RigidBodyBuilder::dynamic()
        .translation(Vector::new(0.0, 0.0, 0.0))
        .build();
    let body_2_handle = rigid_body_set.insert(rigid_body_2);

    /* Create collider 2. Parent it to rigid body 2. */
    let collider_2_handle =
        collider_set.insert_with_parent(collider.build(), body_2_handle, &mut rigid_body_set);

    /* Create other structures necessary for the simulation. */
    let gravity = Vector::ZERO;
    let integration_parameters = IntegrationParameters::default();
    let mut physics_pipeline = PhysicsPipeline::new();
    let mut island_manager = IslandManager::new();
    let mut broad_phase = DefaultBroadPhase::new();
    let mut narrow_phase = NarrowPhase::new();
    let mut impulse_joint_set = ImpulseJointSet::new();
    let mut multibody_joint_set = MultibodyJointSet::new();
    let mut soft_body_set = SoftBodySet::new();
    let mut ccd_solver = CCDSolver::new();
    let physics_hooks = ();
    let event_handler = ();

    physics_pipeline.step(
        gravity,
        &integration_parameters,
        &mut island_manager,
        &mut broad_phase,
        &mut narrow_phase,
        &mut rigid_body_set,
        &mut collider_set,
        &mut impulse_joint_set,
        &mut multibody_joint_set,
        &mut soft_body_set,
        &mut ccd_solver,
        &physics_hooks,
        &event_handler,
    );

    let contact_pair = narrow_phase
        .contact_pair(collider_1_handle, collider_2_handle)
        .expect("The contact pair should exist.");
    assert_eq!(
        contact_pair.manifolds().len(),
        1,
        "There should be a contact manifold."
    );

    let collider_1_position = collider_set.get(collider_1_handle).unwrap().pos;
    let collider_2_position = collider_set.get(collider_2_handle).unwrap().pos;
    assert!((collider_1_position.translation - collider_2_position.translation).length() < 0.5f32);

    /* Parent collider 2 to body 1. */
    collider_set.set_parent(collider_2_handle, Some(body_1_handle), &mut rigid_body_set);
    physics_pipeline.step(
        gravity,
        &integration_parameters,
        &mut island_manager,
        &mut broad_phase,
        &mut narrow_phase,
        &mut rigid_body_set,
        &mut collider_set,
        &mut impulse_joint_set,
        &mut multibody_joint_set,
        &mut soft_body_set,
        &mut ccd_solver,
        &physics_hooks,
        &event_handler,
    );

    let contact_pair = narrow_phase
        .contact_pair(collider_1_handle, collider_2_handle)
        .expect("The contact pair should no longer exist.");
    assert_eq!(
        contact_pair.manifolds().len(),
        0,
        "Colliders with same parent should not be in contact together."
    );

    /* Parent collider 2 back to body 1. */
    collider_set.set_parent(collider_2_handle, Some(body_2_handle), &mut rigid_body_set);
    physics_pipeline.step(
        gravity,
        &integration_parameters,
        &mut island_manager,
        &mut broad_phase,
        &mut narrow_phase,
        &mut rigid_body_set,
        &mut collider_set,
        &mut impulse_joint_set,
        &mut multibody_joint_set,
        &mut soft_body_set,
        &mut ccd_solver,
        &physics_hooks,
        &event_handler,
    );

    let contact_pair = narrow_phase
        .contact_pair(collider_1_handle, collider_2_handle)
        .expect("The contact pair should exist.");
    assert_eq!(
        contact_pair.manifolds().len(),
        1,
        "There should be a contact manifold."
    );
}

/// Ember: collects the collision events in emission order.
#[derive(Default)]
struct EventLog(std::sync::Mutex<Vec<String>>);

impl crate::pipeline::EventHandler for EventLog {
    fn handle_collision_event(
        &self,
        _bodies: &RigidBodySet,
        _colliders: &ColliderSet,
        event: crate::geometry::CollisionEvent,
        _contact_pair: Option<&ContactPair>,
    ) {
        self.0.lock().unwrap().push(std::format!("{event:?}"));
    }

    fn handle_contact_force_event(
        &self,
        _dt: crate::math::Real,
        _bodies: &RigidBodySet,
        _colliders: &ColliderSet,
        _contact_pair: &ContactPair,
        _total_force_magnitude: crate::math::Real,
    ) {
    }

    fn handle_soft_body_tear_event(
        &self,
        _soft_bodies: &SoftBodySet,
        _event: &crate::dynamics::SoftBodyTearEvent,
    ) {
    }
}

/// Ember: everything of the narrow phase and the persistent islands that mirrors the
/// contact graph's edges vec, and the bodies' poses.
fn removal_fingerprint(world: &crate::pipeline::PhysicsWorld) -> String {
    use core::fmt::Write;
    let np = &world.narrow_phase;
    let graph = &np.contact_graph.graph;
    let mut out = String::new();
    for edge in &graph.edges {
        let _ = write!(
            out,
            "{:?}-{:?}/{:?}-{:?} ",
            edge.source(),
            edge.target(),
            edge.weight.collider1,
            edge.weight.collider2
        );
    }
    for node in 0..graph.nodes.len() {
        let ids: Vec<usize> = graph
            .edges(crate::data::graph::NodeIndex::new(node as u32))
            .map(|e| e.id().index())
            .collect();
        let _ = write!(out, "\nnode {node}: {ids:?}");
    }
    let _ = write!(
        out,
        "\nhints {:?}\nforce {:?} {:?} {}\nmasks {:?}\nretired {}\nlocs {:?}\nislands {:?}",
        np.pair_solver_hints,
        np.force_event_pairs,
        np.force_event_pos,
        np.force_list_valid,
        np.body_solver_color_masks,
        np.retired_pairs.len(),
        world.islands.persistent.contact_link_locs(),
        world.islands.persistent.islands,
    );
    for (_, body) in world.bodies.iter() {
        let (t, r) = (body.translation(), body.rotation());
        let _ = write!(out, "\n{:?} {:?}", t, r);
    }
    out
}

/// Ember: removing most pairs at once in bulk (`remove_pairs_in_bulk`) leaves the narrow
/// phase, the islands, the events and the simulation exactly as removing them one by one.
#[test]
fn bulk_pair_removals_match_one_by_one_removals() {
    use crate::pipeline::ActiveEvents;
    use crate::pipeline::PhysicsWorld;

    const COUNT: usize = 70;
    let build = |one_by_one: bool| {
        let mut world = PhysicsWorld::new();
        world.narrow_phase.one_by_one_removals = one_by_one;
        world.insert(
            RigidBodyBuilder::fixed().translation(Vector::new(0.0, -0.5, 0.0)),
            ColliderBuilder::cuboid(500.0, 0.5, 500.0),
        );
        let mut seed = 7u32;
        let mut rnd = move || {
            seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            (seed >> 8) as crate::math::Real / 16_777_216.0
        };
        let mut handles = Vec::new();
        for i in 0..COUNT {
            if i == COUNT / 2 {
                // A sensor inside the pile, among the balls (their pairs' removals interleave
                // with the contact pairs'): its pairs go through the intersection graph.
                world.insert(
                    RigidBodyBuilder::fixed().translation(Vector::new(0.0, 1.0, 0.0)),
                    ColliderBuilder::ball(0.6)
                        .sensor(true)
                        .active_events(ActiveEvents::COLLISION_EVENTS),
                );
            }
            let at = Vector::new(rnd() * 0.3, 1.0 + rnd() * 0.3, rnd() * 0.3);
            let collider = ColliderBuilder::ball(0.5).friction(1.0);
            // Some colliders report events, some do not.
            let collider = if i % 3 == 0 {
                collider.active_events(ActiveEvents::COLLISION_EVENTS)
            } else {
                collider
            };
            handles.push(
                world
                    .insert(RigidBodyBuilder::dynamic().translation(at), collider)
                    .0,
            );
        }
        (world, handles)
    };

    let (mut bulk, handles) = build(false);
    let (mut one_by_one, _) = build(true);
    let (bulk_events, one_by_one_events) = (EventLog::default(), EventLog::default());
    let step = |world: &mut PhysicsWorld, events: &EventLog| world.step_with_events(&(), events);
    for _ in 0..2 {
        step(&mut bulk, &bulk_events);
        step(&mut one_by_one, &one_by_one_events);
    }
    let pairs_before = bulk.narrow_phase.contact_graph.graph.edges.len();

    // Three in four bodies leave the pile for spots of their own: most pairs go, the rest
    // stay and are renumbered.
    for world in [&mut bulk, &mut one_by_one] {
        for (i, handle) in handles.iter().enumerate() {
            if i % 4 != 0 {
                let at = Vector::new(10.0 * i as crate::math::Real, 1.0, 50.0);
                world.bodies[*handle].set_translation(at, true);
            }
        }
    }
    for _ in 0..30 {
        step(&mut bulk, &bulk_events);
        step(&mut one_by_one, &one_by_one_events);
        assert_eq!(removal_fingerprint(&bulk), removal_fingerprint(&one_by_one));
    }
    let pairs_after = bulk.narrow_phase.contact_graph.graph.edges.len();
    // Not vacuous: the bulk path's conditions held, and some pairs stayed.
    assert!(pairs_before >= 2 * 256, "{pairs_before} pairs");
    assert!(
        2 * pairs_after <= pairs_before && pairs_after > 0,
        "{pairs_after} pairs left"
    );
    let events = bulk_events.0.lock().unwrap();
    assert!(
        events
            .iter()
            .any(|e| e.starts_with("Stopped") && e.contains("SENSOR"))
    );
    assert!(
        events
            .iter()
            .any(|e| e.starts_with("Stopped") && !e.contains("SENSOR"))
    );
    assert_eq!(*events, *one_by_one_events.0.lock().unwrap());
}
