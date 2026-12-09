// Added for Ember: see third_party/README.md.
//! Large batches of pair additions and removals: a pile spawned into one spot, part of it
//! pulled away, then all of it scattered and gathered again. The narrow phase looks such
//! batches up in a map of edge indices, the broad phase rebuilds the adjacency lists a
//! large batch of stale pairs touched, and a batch removing most pairs rebuilds the
//! solver graph instead of maintaining it. Afterwards the pairs must be exactly the
//! overlapping ones, each findable from either collider, and the results the same on any
//! number of threads.

use rapier3d::prelude::*;
use std::collections::BTreeSet;
use std::sync::Mutex;

/// Bodies in the pile: 4950 pairs when they all overlap.
const COUNT: usize = 100;

/// Records the collision events in emission order.
#[derive(Default)]
struct EventLog(Mutex<Vec<String>>);

impl EventHandler for EventLog {
    fn handle_collision_event(
        &self,
        _bodies: &RigidBodySet,
        _colliders: &ColliderSet,
        event: CollisionEvent,
        _contact_pair: Option<&ContactPair>,
    ) {
        self.0.lock().unwrap().push(format!("{event:?}"));
    }

    fn handle_contact_force_event(
        &self,
        _dt: Real,
        _bodies: &RigidBodySet,
        _colliders: &ColliderSet,
        _contact_pair: &ContactPair,
        _total_force_magnitude: Real,
    ) {
    }

    fn handle_soft_body_tear_event(&self, _soft_bodies: &SoftBodySet, _event: &SoftBodyTearEvent) {}
}

/// Where each body goes in each phase: a cluster (every body within 0.2 m of its centre,
/// so all of a cluster's unit balls overlap) or a spot of its own, 10 m from any other.
#[derive(Clone, Copy, PartialEq)]
enum Place {
    Cluster(Real),
    Alone,
}

/// The phases: all together (4950 new pairs), a quarter pulled away (1875 removed pairs,
/// fewer than half: the maps without a solver-graph rebuild), everything scattered (3075
/// removed pairs: the rebuild), and everything gathered again.
fn phases() -> [Box<dyn Fn(usize) -> Place>; 4] {
    [
        Box::new(|_| Place::Cluster(0.0)),
        Box::new(|i| Place::Cluster(if i < COUNT / 4 { 100.0 } else { 0.0 })),
        Box::new(|_| Place::Alone),
        Box::new(|_| Place::Cluster(0.0)),
    ]
}

fn position(i: usize, place: Place, jitter: &mut impl FnMut() -> Real) -> Vector {
    let offset = Vector::new(jitter(), jitter(), jitter()) * 0.2;
    match place {
        Place::Cluster(x) => Vector::new(x, 0.0, 0.0) + offset,
        Place::Alone => Vector::new((i % 10) as Real, 5.0, (i / 10) as Real) * 10.0 + offset,
    }
}

/// The contact pairs of the narrow phase, checking that each is found from both colliders
/// and none is listed twice.
fn contact_pairs(world: &PhysicsWorld) -> BTreeSet<(u32, u32)> {
    let mut pairs = BTreeSet::new();
    for pair in world.narrow_phase.contact_pairs() {
        let (a, b) = (pair.collider1, pair.collider2);
        for (x, y) in [(a, b), (b, a)] {
            let found = world.narrow_phase.contact_pair(x, y).expect("pair lookup");
            assert_eq!((found.collider1, found.collider2), (a, b));
        }
        let (a, b) = (a.into_raw_parts().0, b.into_raw_parts().0);
        assert!(pairs.insert((a.min(b), a.max(b))), "pair {a}-{b} listed twice");
    }
    pairs
}

/// Runs every phase on the current thread pool, checking the pairs after each, and returns
/// the bodies' states and the collision events, bit for bit.
fn run() -> Vec<String> {
    let mut world = PhysicsWorld::new();
    world.gravity = Vector::ZERO;
    let mut seed = 12345u64;
    let mut jitter = move || {
        seed = (seed * 1103515245 + 12345) % 2147483648;
        seed as Real / 2147483648.0
    };
    let mut handles = Vec::new();
    for _ in 0..COUNT {
        let (body, collider) = world.insert(
            RigidBodyBuilder::dynamic(),
            ColliderBuilder::ball(0.5).active_events(ActiveEvents::COLLISION_EVENTS),
        );
        handles.push((body, collider));
    }
    let events = EventLog::default();
    let mut record = Vec::new();
    for phase in phases() {
        for (i, &(body, _)) in handles.iter().enumerate() {
            let at = position(i, phase(i), &mut jitter);
            let rb = &mut world.bodies[body];
            rb.set_translation(at, true);
            rb.set_linvel(Vector::ZERO, true);
        }
        world.step_with_events(&(), &events);

        let mut expected = BTreeSet::new();
        for (i, &(_, a)) in handles.iter().enumerate() {
            for (j, &(_, b)) in handles.iter().enumerate().skip(i + 1) {
                if phase(i) != Place::Alone && phase(i) == phase(j) {
                    let (a, b) = (a.into_raw_parts().0, b.into_raw_parts().0);
                    expected.insert((a.min(b), a.max(b)));
                }
            }
        }
        assert_eq!(contact_pairs(&world), expected);
        assert!(
            world
                .narrow_phase
                .contact_pairs()
                .all(|p| p.has_any_active_contact()),
            "every listed pair overlaps"
        );

        record.extend(world.bodies.iter().map(|(h, rb)| {
            format!(
                "{} {:?} {:?} {:?} {:?}",
                h.into_raw_parts().0,
                rb.translation(),
                rb.rotation(),
                rb.linvel(),
                rb.angvel()
            )
        }));
    }
    record.extend(events.0.into_inner().unwrap());
    record
}

#[test]
fn large_batches_keep_exactly_the_overlapping_pairs() {
    let _ = run();
}

#[cfg(feature = "parallel")]
#[test]
fn large_batches_are_identical_on_any_number_of_threads() {
    let on = |threads: usize| {
        rayon::ThreadPoolBuilder::new()
            .num_threads(threads)
            .build()
            .unwrap()
            .install(run)
    };
    let one = on(1);
    assert_eq!(one, on(3));
    assert_eq!(one, on(8));
}
