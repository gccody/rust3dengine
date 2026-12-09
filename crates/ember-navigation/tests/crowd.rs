//! Crowd steering: many agents crossing through each other, links and determinism.

mod common;

use common::*;
use ember_navigation::glam::Vec3;
use ember_navigation::{
    AgentId, AgentParams, AgentState, Crowd, CrowdEvent, CrowdObstacle, InputGeometry, LinkKind,
    MoveRequest, NavMesh, OffMeshLink,
};

fn arena() -> NavMesh {
    let mut g = InputGeometry::new();
    floor(&mut g, -25.0, -25.0, 25.0, 25.0, 0.0);
    let mut cfg = config();
    cfg.cell_size = 0.2;
    cfg.cell_height = 0.1;
    cfg.tile_size = 64;
    bake_with(g, cfg)
}

/// 100 agents in two facing groups swap sides. Returns the final positions and the worst
/// overlap seen.
fn cross(mesh: &NavMesh) -> (Vec<Vec3>, f32, usize) {
    let mut crowd = Crowd::new();
    let params = AgentParams {
        radius: 0.4,
        max_speed: 3.0,
        max_acceleration: 10.0,
        stopping_distance: 0.2,
        ..AgentParams::default()
    };
    let mut goals = Vec::new();
    for i in 0..100u64 {
        let row = (i % 50) as f32;
        let side = if i < 50 { -1.0 } else { 1.0 };
        // Two columns per side, 1.2 m apart, rows 1.6 m apart (so agents can file through
        // the front column to reach the back one).
        let z = -19.2 + (row / 2.0).floor() * 1.6;
        let x = side * (14.0 + (row as u64 % 2) as f32 * 1.2);
        let start = Vec3::new(x, 0.0, z);
        let goal = Vec3::new(-x, 0.0, z + side * 0.3);
        crowd.add_agent(AgentId(i), params, start, mesh);
        assert!(crowd.request(AgentId(i), MoveRequest::Target(goal)));
        goals.push(goal);
    }
    let dt = 1.0 / 30.0;
    let mut worst_overlap: f32 = 0.0;
    let mut arrived = std::collections::BTreeSet::new();
    let mut steps = 0;
    for step in 0..30 * 60 {
        steps = step;
        for ev in crowd.update(mesh, dt) {
            if let CrowdEvent::Arrived(id) = ev {
                arrived.insert(id);
            }
        }
        let pos: Vec<Vec3> = crowd.ids().map(|id| crowd.agent(id).unwrap().pos).collect();
        for i in 0..pos.len() {
            for j in i + 1..pos.len() {
                let d = Vec3::new(pos[i].x - pos[j].x, 0.0, pos[i].z - pos[j].z).length();
                worst_overlap = worst_overlap.max(0.8 - d);
            }
        }
        if arrived.len() == 100 {
            break;
        }
    }
    // Let agents jostled after arriving walk back to their goals.
    for _ in 0..90 {
        crowd.update(mesh, dt);
    }
    let pos: Vec<Vec3> = crowd.ids().map(|id| crowd.agent(id).unwrap().pos).collect();
    for (i, (p, g)) in pos.iter().zip(&goals).enumerate() {
        let d = Vec3::new(p.x - g.x, 0.0, p.z - g.z).length();
        assert!(
            d < 1.0,
            "agent {i} stopped {d} m from its goal at {p} (goal {g}) after {steps} steps"
        );
    }
    let missing: Vec<String> = crowd
        .ids()
        .filter(|id| !arrived.contains(id))
        .map(|id| {
            let a = crowd.agent(id).unwrap();
            let near = pos
                .iter()
                .filter(|p| p.distance(a.pos) > 1e-3)
                .map(|p| p.distance(a.pos))
                .fold(f32::MAX, f32::min);
            format!(
                "{id:?} {:?} at {} goal {} vel {} desired {} nearest neighbour {near} partial {} corners {:?}",
                a.state,
                a.pos,
                goals[id.0 as usize],
                a.vel,
                a.desired_vel,
                a.is_partial(),
                a.corners()
            )
        })
        .collect();
    assert!(
        missing.is_empty(),
        "agents that never arrived:\n{}",
        missing.join("\n")
    );
    (pos, worst_overlap, steps)
}

#[test]
fn hundred_agents_cross_without_overlap_or_deadlock() {
    let mesh = arena();
    let (pos_a, overlap, steps) = cross(&mesh);
    assert!(overlap < 0.12, "agents overlapped by {overlap} m");
    assert!(steps < 30 * 30, "took {steps} steps");
    // Deterministic: the same run gives the same result bit for bit.
    let (pos_b, _, steps_b) = cross(&mesh);
    assert_eq!(steps, steps_b);
    assert_eq!(pos_a, pos_b);
}

#[test]
fn agents_steer_around_obstacles_and_traverse_links() {
    let mut g = InputGeometry::new();
    floor(&mut g, 0.0, 0.0, 10.0, 6.0, 0.0);
    floor(&mut g, 13.0, 0.0, 23.0, 6.0, 0.0);
    let mut mesh = bake(g);
    mesh.set_off_mesh_links(vec![OffMeshLink {
        start: Vec3::new(9.4, 0.0, 3.0),
        end: Vec3::new(13.6, 0.0, 3.0),
        radius: 0.5,
        bidirectional: true,
        cost: 1.0,
        area: 1,
        kind: LinkKind::Straight,
        user_id: 1,
    }]);
    let mut crowd = Crowd::new();
    crowd.add_agent(
        AgentId(1),
        AgentParams::default(),
        Vec3::new(1.0, 0.0, 3.0),
        &mesh,
    );
    crowd.set_obstacles(vec![CrowdObstacle {
        pos: Vec3::new(5.0, 0.5, 3.0),
        radius: 0.6,
        half_height: 1.0,
        vel: Vec3::ZERO,
    }]);
    crowd.request(AgentId(1), MoveRequest::Target(Vec3::new(21.0, 0.0, 3.0)));
    let mut events = Vec::new();
    let mut min_obstacle_dist = f32::MAX;
    for _ in 0..600 {
        events.extend(crowd.update(&mesh, 1.0 / 30.0));
        let a = crowd.agent(AgentId(1)).unwrap();
        let d = Vec3::new(a.pos.x - 5.0, 0.0, a.pos.z - 3.0).length();
        min_obstacle_dist = min_obstacle_dist.min(d);
        if a.state == AgentState::Arrived {
            break;
        }
    }
    let a = crowd.agent(AgentId(1)).unwrap();
    assert_eq!(a.state, AgentState::Arrived, "{:?} at {}", a.state, a.pos);
    assert!(a.pos.distance(Vec3::new(21.0, 0.0, 3.0)) < 0.5);
    assert!(
        min_obstacle_dist > 0.6 + 0.4 - 0.1,
        "passed {min_obstacle_dist} m from the obstacle"
    );
    assert!(
        events
            .iter()
            .any(|e| matches!(e, CrowdEvent::LinkStarted(..)))
    );
    assert!(
        events
            .iter()
            .any(|e| matches!(e, CrowdEvent::LinkFinished(..)))
    );
    assert!(events.iter().any(|e| matches!(e, CrowdEvent::Arrived(..))));
    assert_eq!(a.remaining_distance(), 0.0_f32.max(a.remaining_distance()));
    // Stop clears the target.
    crowd.request(AgentId(1), MoveRequest::Stop);
    assert!(!crowd.agent(AgentId(1)).unwrap().has_path());
}

#[test]
fn unreachable_targets_end_partial_and_arrive_at_the_closest_point() {
    let mut g = InputGeometry::new();
    floor(&mut g, 0.0, 0.0, 10.0, 6.0, 0.0);
    floor(&mut g, 13.0, 0.0, 23.0, 6.0, 0.0);
    let mesh = bake(g);
    let mut crowd = Crowd::new();
    crowd.add_agent(
        AgentId(3),
        AgentParams::default(),
        Vec3::new(1.0, 0.0, 3.0),
        &mesh,
    );
    crowd.request(AgentId(3), MoveRequest::Target(Vec3::new(20.0, 0.0, 3.0)));
    for _ in 0..300 {
        crowd.update(&mesh, 1.0 / 30.0);
    }
    let a = crowd.agent(AgentId(3)).unwrap();
    assert!(a.is_partial());
    assert_eq!(a.state, AgentState::Arrived);
    assert!((a.pos.x - 9.6).abs() < 0.3, "{}", a.pos);
}

#[test]
fn agents_jump_along_the_arc_of_jump_links() {
    let mut g = InputGeometry::new();
    floor(&mut g, 0.0, 0.0, 10.0, 6.0, 0.0);
    floor(&mut g, 13.0, 0.0, 23.0, 6.0, 1.0);
    let mut mesh = bake(g);
    let height = 1.5;
    mesh.set_off_mesh_links(vec![OffMeshLink {
        start: Vec3::new(9.4, 0.0, 3.0),
        end: Vec3::new(13.6, 1.0, 3.0),
        radius: 0.5,
        bidirectional: false,
        cost: 1.0,
        area: 1,
        kind: LinkKind::Jump { height },
        user_id: 1,
    }]);
    let mut crowd = Crowd::new();
    crowd.add_agent(
        AgentId(1),
        AgentParams::default(),
        Vec3::new(2.0, 0.0, 3.0),
        &mesh,
    );
    crowd.request(AgentId(1), MoveRequest::Target(Vec3::new(20.0, 1.0, 3.0)));
    let mut top: f32 = 0.0;
    let mut kinds = Vec::new();
    let mut max_remaining: f32 = 0.0;
    let mut rose = false;
    for _ in 0..600 {
        crowd.update(&mesh, 1.0 / 60.0);
        let a = crowd.agent(AgentId(1)).unwrap();
        max_remaining = max_remaining.max(a.remaining_distance());
        if let Some((_, kind, t)) = a.link_progress() {
            assert!((0.0..=1.0).contains(&t));
            kinds.push(kind);
            top = top.max(a.pos.y);
            rose |= a.vel.y > 0.5;
            // Between the ends the agent is in the air, above the straight line.
            let chord_y = a.pos.x.clamp(9.4, 13.6) - 9.4;
            if t > 0.1 && t < 0.9 {
                assert!(a.pos.y > chord_y / 4.2, "{} at t {t}", a.pos);
            }
        }
        if a.state == AgentState::Arrived {
            break;
        }
    }
    let a = crowd.agent(AgentId(1)).unwrap();
    assert_eq!(a.state, AgentState::Arrived, "{:?} at {}", a.state, a.pos);
    assert!(!kinds.is_empty() && kinds.iter().all(|k| *k == LinkKind::Jump { height }));
    // The apex is the jump height above the higher end (sampled at 60 Hz).
    assert!((top - (1.0 + height)).abs() < 0.1, "apex {top}");
    assert!(rose, "the velocity follows the arc");
    // The remaining distance counted the arc, which is longer than the straight lines.
    assert!(max_remaining > 18.0 + 0.5, "{max_remaining}");
}

#[test]
fn agents_on_different_meshes_walk_their_own_and_avoid_each_other() {
    // One corridor floor, baked for small and large agents: the large mesh keeps farther
    // from the walls.
    let mut g = InputGeometry::new();
    floor(&mut g, 0.0, 0.0, 20.0, 4.0, 0.0);
    let small = bake(g.clone());
    let mut cfg = config();
    cfg.agent_radius = 1.0;
    let large = bake_with(g, cfg);
    let bounds = |m: &NavMesh| m.bounds().unwrap();
    assert!(bounds(&large).min.z > bounds(&small).min.z + 0.4);
    let meshes = [&small, &large];
    let mut crowd = Crowd::new();
    let big = AgentParams {
        radius: 1.0,
        mesh: 1,
        ..AgentParams::default()
    };
    crowd.add_agent(
        AgentId(1),
        AgentParams::default(),
        Vec3::new(2.0, 0.0, 2.0),
        &small,
    );
    crowd.add_agent(AgentId(2), big, Vec3::new(18.0, 0.0, 2.0), &large);
    crowd.request(AgentId(1), MoveRequest::Target(Vec3::new(18.0, 0.0, 2.0)));
    crowd.request(AgentId(2), MoveRequest::Target(Vec3::new(2.0, 0.0, 2.0)));
    let mut closest = f32::MAX;
    let mut big_min_z = f32::MAX;
    for _ in 0..60 * 20 {
        crowd.update_meshes(&meshes, 1.0 / 60.0);
        let (a, b) = (
            crowd.agent(AgentId(1)).unwrap(),
            crowd.agent(AgentId(2)).unwrap(),
        );
        closest = closest.min(Vec3::new(a.pos.x - b.pos.x, 0.0, a.pos.z - b.pos.z).length());
        big_min_z = big_min_z.min(b.pos.z);
        if a.state == AgentState::Arrived && b.state == AgentState::Arrived {
            break;
        }
    }
    assert_eq!(crowd.agent(AgentId(1)).unwrap().state, AgentState::Arrived);
    assert_eq!(crowd.agent(AgentId(2)).unwrap().state, AgentState::Arrived);
    assert!(closest > 1.4 - 0.2, "they passed {closest} m apart");
    assert!(
        big_min_z >= bounds(&large).min.z - 0.05,
        "the big agent kept to its mesh"
    );
    // A mesh index without a mesh leaves the agent invalid; moving it back re-plans.
    crowd.set_params(AgentId(2), AgentParams { mesh: 5, ..big });
    crowd.request(AgentId(2), MoveRequest::Target(Vec3::new(10.0, 0.0, 2.0)));
    crowd.update_meshes(&meshes, 1.0 / 60.0);
    assert_eq!(crowd.agent(AgentId(2)).unwrap().state, AgentState::Invalid);
    crowd.set_params(AgentId(2), big);
    for _ in 0..60 * 10 {
        crowd.update_meshes(&meshes, 1.0 / 60.0);
    }
    let b = crowd.agent(AgentId(2)).unwrap();
    assert_eq!(b.state, AgentState::Arrived, "{:?}", b.state);
    assert!(b.pos.distance(Vec3::new(10.0, 0.0, 2.0)) < 0.5);
}
