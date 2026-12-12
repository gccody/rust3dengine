//! Animation graphs on a real character: the Fox of `projects/many_foxes` (clips Survey,
//! Walk, Run) driven by the graph the editor generates for it (a "Locomotion" blend space
//! from Survey through Walk to Run by `speed`), plus a trigger state, graph notifies, hot
//! reloading and the errors scripts see.

use std::path::PathBuf;
use std::sync::Arc;

use ember_runtime::Simulation;
use ember_runtime::animation::{
    graph_snapshot, reload_graph, set_graph_parameter, snapshot, update,
};
use ember_runtime::audio::Audio;
use ember_runtime::core::anim_graph::{
    AnimCondition, AnimGraph, AnimMotion, AnimParameter, AnimState, AnimTransition, ConditionOp,
    ParamKind, graph_to_ron,
};
use ember_runtime::core::assets::AssetSource;
use ember_runtime::core::pak::{PakAssetSource, PakWriter};
use ember_runtime::core::project::SimulationSettings;
use ember_runtime::core::scene::{SceneFile, SceneSettings};
use ember_runtime::core::{AnimationEvent, Animator, EntityId, World};
use ember_runtime::render::{instantiate_model, load_model_nodes};

const DT: f64 = 1.0 / 60.0;

fn fox_bytes() -> Vec<u8> {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../projects/many_foxes/assets/models/Fox.glb");
    std::fs::read(path).unwrap()
}

/// The generated fox graph with a "Sit" state entered by a trigger from any state (Survey
/// played once) that returns to locomotion at its exit time, and a notify on Walk.
fn fox_graph() -> AnimGraph {
    let mut g = AnimGraph::for_clips(
        "Fox.glb",
        &[
            ("Survey".into(), 3.4),
            ("Walk".into(), 0.7),
            ("Run".into(), 0.6),
        ],
    );
    g.parameters.push(AnimParameter {
        name: "sit".into(),
        kind: ParamKind::Trigger,
        default: 0.0,
    });
    let layer = &mut g.layers[0];
    layer.states.push(AnimState {
        name: "Sit".into(),
        motion: AnimMotion::Clip {
            clip: "Survey".into(),
        },
        looping: false,
        ..AnimState::default()
    });
    layer.transitions.push(AnimTransition {
        from: String::new(),
        to: "Sit".into(),
        duration: 0.25,
        conditions: vec![AnimCondition {
            parameter: "sit".into(),
            op: ConditionOp::IsTrue,
            value: 0.0,
        }],
        ..AnimTransition::default()
    });
    layer.transitions.push(AnimTransition {
        from: "Sit".into(),
        to: "Locomotion".into(),
        duration: 0.25,
        exit_time: Some(1.0),
        ..AnimTransition::default()
    });
    g.events.push(AnimationEvent {
        clip: "Walk".into(),
        name: "footstep".into(),
        time: 0.1,
    });
    g
}

fn fox_sim(graph: &AnimGraph) -> (Simulation, EntityId) {
    let mut w = PakWriter::new();
    w.add("Fox.glb", fox_bytes()).unwrap();
    w.add(
        "fox.animgraph.ron",
        graph_to_ron(graph).unwrap().into_bytes(),
    )
    .unwrap();
    let assets: Arc<dyn AssetSource> = Arc::new(PakAssetSource::from_bytes(w.to_bytes()).unwrap());
    let layout = load_model_nodes(assets.as_ref(), "Fox.glb").unwrap();
    let mut world = World::new();
    let fox = instantiate_model(&mut world, &layout, "Fox.glb", "Fox");
    let mut a = (*world.get::<Animator>(fox).unwrap()).clone();
    a.graph = "fox.animgraph.ron".into();
    a.autoplay = "Run".into(); // ignored: the graph decides
    world.insert(fox, a).unwrap();
    let scene = SceneFile::from_world(&world, "Fox", SceneSettings::default());
    let mut sim = Simulation::new(
        &scene,
        assets,
        Audio::silent(),
        &SimulationSettings::default(),
    )
    .unwrap();
    sim.start();
    (sim, fox)
}

fn run(sim: &mut Simulation, seconds: f64) -> Vec<String> {
    let mut fired = Vec::new();
    for _ in 0..(seconds / DT).round() as usize {
        fired.extend(update(&mut sim.state, DT).into_iter().map(|(_, n)| n));
    }
    fired
}

fn weights(sim: &Simulation, fox: EntityId) -> Vec<(String, f32)> {
    graph_snapshot(&sim.state, fox).unwrap().layers[0]
        .blend
        .clone()
        .map(|b| b.weights)
        .unwrap_or_default()
}

fn weight(w: &[(String, f32)], clip: &str) -> f32 {
    w.iter().filter(|(c, _)| c == clip).map(|(_, v)| v).sum()
}

#[test]
fn the_fox_walks_and_runs_by_speed() {
    let (mut sim, fox) = fox_sim(&fox_graph());
    run(&mut sim, 0.1);
    let snap = graph_snapshot(&sim.state, fox).unwrap();
    assert!(snap.warnings.is_empty(), "{:?}", snap.warnings);
    assert_eq!(snap.layers[0].state.as_deref(), Some("Locomotion"));
    // The animator's autoplay is ignored: the base layer plays the blend space.
    assert_eq!(
        snapshot(&sim.state, fox).unwrap().layers[0]
            .clips
            .last()
            .unwrap()
            .clip,
        "Locomotion"
    );
    let w = weights(&sim, fox);
    assert!((weight(&w, "Survey") - 1.0).abs() < 1e-5, "{w:?}");

    for (speed, survey, walk, run_w) in [
        (1.5, 0.0, 1.0, 0.0),
        (3.25, 0.0, 0.5, 0.5),
        (5.0, 0.0, 0.0, 1.0),
        (9.0, 0.0, 0.0, 1.0),
        (0.75, 0.5, 0.5, 0.0),
    ] {
        set_graph_parameter(&mut sim.state, fox, "speed", speed).unwrap();
        run(&mut sim, 0.05);
        let w = weights(&sim, fox);
        for (clip, want) in [("Survey", survey), ("Walk", walk), ("Run", run_w)] {
            assert!(
                (weight(&w, clip) - want).abs() < 1e-4,
                "speed {speed}: {clip} weighs {} (want {want}); {w:?}",
                weight(&w, clip)
            );
        }
    }

    // Walking fires the graph's footstep notify once per Walk cycle (the walk dominates).
    set_graph_parameter(&mut sim.state, fox, "speed", 1.5).unwrap();
    let fired = run(&mut sim, 2.0);
    let steps = fired.iter().filter(|n| *n == "footstep").count();
    assert!(steps >= 2, "{fired:?}");
}

#[test]
fn triggers_states_and_hot_reload() {
    let (mut sim, fox) = fox_sim(&fox_graph());
    run(&mut sim, 0.1);
    set_graph_parameter(&mut sim.state, fox, "sit", 1.0).unwrap();
    run(&mut sim, DT);
    let snap = graph_snapshot(&sim.state, fox).unwrap();
    assert_eq!(snap.layers[0].state.as_deref(), Some("Sit"));
    let t = snap.layers[0].transition.as_ref().unwrap();
    assert_eq!(
        (t.from.as_deref(), t.to.as_str()),
        (Some("Locomotion"), "Sit")
    );
    assert!(t.progress > 0.0 && t.progress < 1.0);
    // The trigger was consumed.
    assert_eq!(
        snap.parameters
            .iter()
            .find(|p| p.name == "sit")
            .unwrap()
            .value,
        0.0
    );
    // Survey (the clip of Sit) is long; Sit leaves at its exit time.
    let survey = 3.4;
    run(&mut sim, survey * 0.8);
    assert_eq!(
        graph_snapshot(&sim.state, fox).unwrap().layers[0]
            .state
            .as_deref(),
        Some("Sit")
    );
    run(&mut sim, survey * 0.3);
    assert_eq!(
        graph_snapshot(&sim.state, fox).unwrap().layers[0]
            .state
            .as_deref(),
        Some("Locomotion")
    );

    // Hot reload keeps the parameters and the state.
    set_graph_parameter(&mut sim.state, fox, "speed", 4.0).unwrap();
    run(&mut sim, 0.1);
    reload_graph(&mut sim.state, "fox.animgraph.ron");
    let snap = graph_snapshot(&sim.state, fox).unwrap();
    assert_eq!(snap.layers[0].state.as_deref(), Some("Locomotion"));
    assert_eq!(snap.parameters[0].value, 4.0);

    // Errors name the problem.
    let e = set_graph_parameter(&mut sim.state, fox, "jump", 1.0).unwrap_err();
    assert!(e.contains("speed, sit"), "{e}");
}

#[test]
fn a_broken_graph_is_reported_and_the_animator_keeps_working() {
    let mut g = fox_graph();
    g.layers[0].states[0].motion = AnimMotion::Clip {
        clip: "Gallop".into(),
    };
    let (mut sim, fox) = fox_sim(&g);
    run(&mut sim, 0.1);
    let warnings = graph_snapshot(&sim.state, fox).unwrap().warnings;
    assert!(
        warnings.iter().any(|w| w.contains("no clip \"Gallop\"")),
        "{warnings:?}"
    );
    let logged = sim
        .state
        .log
        .entries()
        .any(|e| e.message.contains("Gallop"));
    assert!(logged);
    // A graph file that does not parse is an error in the log, and the animator plays no
    // graph (scripts get a clear error).
    let mut w = PakWriter::new();
    w.add("Fox.glb", fox_bytes()).unwrap();
    w.add("bad.animgraph.ron", b"(layers: 7)".to_vec()).unwrap();
    let assets: Arc<dyn AssetSource> = Arc::new(PakAssetSource::from_bytes(w.to_bytes()).unwrap());
    let layout = load_model_nodes(assets.as_ref(), "Fox.glb").unwrap();
    let mut world = World::new();
    let fox = instantiate_model(&mut world, &layout, "Fox.glb", "Fox");
    let mut a = (*world.get::<Animator>(fox).unwrap()).clone();
    a.graph = "bad.animgraph.ron".into();
    world.insert(fox, a).unwrap();
    let scene = SceneFile::from_world(&world, "Fox", SceneSettings::default());
    let mut sim = Simulation::new(
        &scene,
        assets,
        Audio::silent(),
        &SimulationSettings::default(),
    )
    .unwrap();
    sim.start();
    run(&mut sim, 0.1);
    assert!(graph_snapshot(&sim.state, fox).is_none());
    let e = set_graph_parameter(&mut sim.state, fox, "speed", 1.0).unwrap_err();
    assert!(e.contains("could not be loaded"), "{e}");
}

/// Parameter drivers: moving the fox sets `speed` without a script, smoothed; a teleport
/// reads as standing still; a driver of a missing parameter is reported once.
#[test]
fn drivers_set_the_speed_from_the_motion() {
    use ember_runtime::core::{DriverSource, ParamDriver, Transform};
    let (mut sim, fox) = fox_sim(&fox_graph());
    let mut a = (*sim.state.world.get::<Animator>(fox).unwrap()).clone();
    a.drivers = vec![
        ParamDriver {
            smoothing: 0.0,
            ..ParamDriver::new("speed", DriverSource::HorizontalSpeed)
        },
        ParamDriver::new("missing", DriverSource::TurnRate),
    ];
    sim.state.world.insert(fox, a).unwrap();
    let speed = |sim: &Simulation| {
        graph_snapshot(&sim.state, fox)
            .unwrap()
            .parameters
            .iter()
            .find(|p| p.name == "speed")
            .unwrap()
            .value
    };
    let mut x = 0.0f32;
    let mut step = |sim: &mut Simulation, dx: f32| {
        x += dx;
        let mut t = *sim.state.world.get::<Transform>(fox).unwrap();
        t.translation.x = x;
        sim.state.world.insert(fox, t).unwrap();
        update(&mut sim.state, DT);
    };
    step(&mut sim, 0.0);
    // 3 m/s over the ground: walk and run share the blend.
    for _ in 0..10 {
        step(&mut sim, 3.0 * DT as f32);
    }
    assert!((speed(&sim) - 3.0).abs() < 1e-3, "{}", speed(&sim));
    let w = weights(&sim, fox);
    assert!(weight(&w, "Walk") > 0.3 && weight(&w, "Run") > 0.3, "{w:?}");
    // Standing still.
    step(&mut sim, 0.0);
    assert!(speed(&sim).abs() < 1e-3);
    // A teleport is not a sprint.
    step(&mut sim, 1000.0);
    assert!(speed(&sim).abs() < 1e-3, "{}", speed(&sim));
    let warnings = sim
        .state
        .log
        .entries()
        .filter(|e| e.message.contains("\"missing\""))
        .count();
    assert_eq!(warnings, 1, "reported once");
}
