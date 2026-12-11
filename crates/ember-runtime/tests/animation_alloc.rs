//! Allocation cap of the per-frame animation update.
//!
//! This test binary installs a counting global allocator, so it lives in its own file: the
//! counter sees every allocation of the process, and only this binary pays for it. The
//! `unsafe` below is the `GlobalAlloc` contract itself (forwarding to the system allocator);
//! nothing else in the engine needs it.

use std::alloc::{GlobalAlloc, Layout, System};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use ember_runtime::Simulation;
use ember_runtime::audio::Audio;
use ember_runtime::core::assets::AssetSource;
use ember_runtime::core::pak::{PakAssetSource, PakWriter};
use ember_runtime::core::project::SimulationSettings;
use ember_runtime::core::scene::{SceneFile, SceneSettings};
use ember_runtime::core::{AnimationEvent, Animator, World};
use ember_runtime::render::{instantiate_model, load_model_nodes};
use ember_runtime::renderer::samples;

struct Counting;

static ALLOCATIONS: AtomicUsize = AtomicUsize::new(0);

#[allow(unsafe_code)]
// SAFETY: every method forwards to the system allocator with the caller's arguments, so the
// `GlobalAlloc` contract is upheld by `System`; the counter is a relaxed atomic.
unsafe impl GlobalAlloc for Counting {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        ALLOCATIONS.fetch_add(1, Ordering::Relaxed);
        // SAFETY: same layout contract as the caller's.
        unsafe { System.alloc(layout) }
    }

    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        // SAFETY: `ptr` was allocated by `System` with `layout`.
        unsafe { System.dealloc(ptr, layout) }
    }

    unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
        ALLOCATIONS.fetch_add(1, Ordering::Relaxed);
        // SAFETY: `ptr` was allocated by `System` with `layout`.
        unsafe { System.realloc(ptr, layout, new_size) }
    }
}

#[global_allocator]
static GLOBAL: Counting = Counting;

/// The counter is process-wide: the tests of this binary measure one at a time.
static MEASURING: std::sync::Mutex<()> = std::sync::Mutex::new(());

/// Average allocations of one `animation::update` with `n` arms playing (with crossfades,
/// a second layer, root motion and event markers that do not fire every frame).
fn allocations_per_update(n: usize) -> usize {
    let mut w = PakWriter::new();
    w.add("arm.glb", samples::rigged_arm_glb().unwrap())
        .unwrap();
    let assets: Arc<dyn AssetSource> = Arc::new(PakAssetSource::from_bytes(w.to_bytes()).unwrap());
    let layout = load_model_nodes(assets.as_ref(), "arm.glb").unwrap();
    let mut world = World::new();
    let mut roots = Vec::new();
    for i in 0..n {
        let root = instantiate_model(&mut world, &layout, "arm.glb", &format!("Arm{i}"));
        let mut a = (*world.get::<Animator>(root).unwrap()).clone();
        a.autoplay = "wave".into();
        a.root_motion = true;
        a.events.push(AnimationEvent {
            clip: "wave".into(),
            name: "peak".into(),
            time: 1.0,
        });
        world.insert(root, a).unwrap();
        roots.push(root);
    }
    let scene = SceneFile::from_world(&world, "Alloc", SceneSettings::default());
    let mut sim = Simulation::new(
        &scene,
        assets,
        Audio::silent(),
        &SimulationSettings::default(),
    )
    .unwrap();
    sim.start();
    for &root in &roots {
        ember_runtime::animation::seek(&mut sim.state, root, "wave", 0.1).unwrap();
        // A second, half-weight layer playing a cubic-spline clip.
        ember_runtime::animation::play_on_layer(&mut sim.state, root, 1, "bend", true, 0.5)
            .unwrap();
    }
    // Warm up: runtimes, pose buffers and scratch vectors reach their final sizes.
    for _ in 0..10 {
        let _ = ember_runtime::animation::update(&mut sim.state, 1.0 / 60.0);
    }
    // 30 frames of 1/60 s from t = ~0.27 s: no event marker is crossed.
    let frames = 30;
    let before = ALLOCATIONS.load(Ordering::Relaxed);
    for _ in 0..frames {
        let fired = ember_runtime::animation::update(&mut sim.state, 1.0 / 60.0);
        assert!(fired.is_empty());
    }
    let after = ALLOCATIONS.load(Ordering::Relaxed);
    (after - before) / frames
}

#[test]
fn steady_state_animation_update_does_not_allocate_per_character() {
    let _one_at_a_time = MEASURING
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let few = allocations_per_update(2);
    let many = allocations_per_update(40);
    // Two allocations per update: the view that reads the animators and the pose writer.
    // From 64 animators the poses are sampled and written on the thread pool: the view,
    // the list of runtimes handed to the pool and the batches of the parallel write,
    // however large the crowd.
    let crowd = allocations_per_update(100);
    let bigger = allocations_per_update(300);
    eprintln!(
        "allocations per update: 2 animators {few}, 40 animators {many}, 100 animators {crowd}, 300 animators {bigger}"
    );
    assert!(
        many <= few + 1,
        "allocations grow with the number of animators: {few} -> {many}"
    );
    assert!(many <= 2, "{many} allocations per update");
    assert!(
        bigger <= crowd + 1,
        "allocations grow with the crowd: {crowd} -> {bigger}"
    );
    assert!(crowd <= 3, "{crowd} allocations per update");
}

/// Average allocations of one `animation::update` with `n` arms driven by an animation
/// graph whose parameter flips every 6 frames, so the arms keep crossfading between a clip
/// state and a blend-space state.
fn graph_allocations_per_update(n: usize) -> usize {
    use ember_runtime::core::anim_graph::{
        AnimCondition, AnimGraph, AnimLayer, AnimMotion, AnimParameter, AnimState, AnimTransition,
        BlendPoint1D, ConditionOp, ParamKind, graph_to_ron,
    };
    let graph = AnimGraph {
        parameters: vec![AnimParameter {
            name: "speed".into(),
            kind: ParamKind::Float,
            default: 0.0,
        }],
        layers: vec![AnimLayer {
            entry: "Idle".into(),
            states: vec![
                AnimState {
                    name: "Idle".into(),
                    motion: AnimMotion::Clip {
                        clip: "wave".into(),
                    },
                    ..AnimState::default()
                },
                AnimState {
                    name: "Move".into(),
                    motion: AnimMotion::Blend1D {
                        parameter: "speed".into(),
                        points: vec![
                            BlendPoint1D {
                                clip: "bend".into(),
                                value: 0.0,
                            },
                            BlendPoint1D {
                                clip: "walk".into(),
                                value: 2.0,
                            },
                        ],
                    },
                    ..AnimState::default()
                },
            ],
            transitions: vec![
                AnimTransition {
                    from: "Idle".into(),
                    to: "Move".into(),
                    duration: 0.05,
                    conditions: vec![AnimCondition {
                        parameter: "speed".into(),
                        op: ConditionOp::Greater,
                        value: 0.5,
                    }],
                    ..AnimTransition::default()
                },
                AnimTransition {
                    from: "Move".into(),
                    to: "Idle".into(),
                    duration: 0.05,
                    conditions: vec![AnimCondition {
                        parameter: "speed".into(),
                        op: ConditionOp::Less,
                        value: 0.5,
                    }],
                    ..AnimTransition::default()
                },
            ],
            ..AnimLayer::default()
        }],
        ..AnimGraph::default()
    };
    let mut w = PakWriter::new();
    w.add("arm.glb", samples::rigged_arm_glb().unwrap())
        .unwrap();
    w.add(
        "arm.animgraph.ron",
        graph_to_ron(&graph).unwrap().into_bytes(),
    )
    .unwrap();
    let assets: Arc<dyn AssetSource> = Arc::new(PakAssetSource::from_bytes(w.to_bytes()).unwrap());
    let layout = load_model_nodes(assets.as_ref(), "arm.glb").unwrap();
    let mut world = World::new();
    let mut roots = Vec::new();
    for i in 0..n {
        let root = instantiate_model(&mut world, &layout, "arm.glb", &format!("Arm{i}"));
        let mut a = (*world.get::<Animator>(root).unwrap()).clone();
        a.graph = "arm.animgraph.ron".into();
        world.insert(root, a).unwrap();
        roots.push(root);
    }
    let scene = SceneFile::from_world(&world, "Alloc", SceneSettings::default());
    let mut sim = Simulation::new(
        &scene,
        assets,
        Audio::silent(),
        &SimulationSettings::default(),
    )
    .unwrap();
    sim.start();
    let flip = |sim: &mut Simulation, frame: usize| {
        if frame.is_multiple_of(6) {
            let speed = if (frame / 6).is_multiple_of(2) {
                1.5
            } else {
                0.0
            };
            for &root in &roots {
                ember_runtime::animation::set_graph_parameter(&mut sim.state, root, "speed", speed)
                    .unwrap();
            }
        }
    };
    // Warm up through a few transitions both ways.
    for frame in 0..48 {
        flip(&mut sim, frame);
        let _ = ember_runtime::animation::update(&mut sim.state, 1.0 / 60.0);
    }
    let frames = 48;
    let before = ALLOCATIONS.load(Ordering::Relaxed);
    for frame in 48..48 + frames {
        flip(&mut sim, frame);
        let _ = ember_runtime::animation::update(&mut sim.state, 1.0 / 60.0);
    }
    let after = ALLOCATIONS.load(Ordering::Relaxed);
    // The last flip (frame 90) set speed 0: back in Idle.
    assert_eq!(
        ember_runtime::animation::graph_snapshot(&sim.state, roots[0])
            .unwrap()
            .layers[0]
            .state
            .as_deref(),
        Some("Idle")
    );
    (after - before) / frames
}

#[test]
fn graph_driven_animators_do_not_allocate_per_character() {
    let _one_at_a_time = MEASURING
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let few = graph_allocations_per_update(2);
    let many = graph_allocations_per_update(40);
    let crowd = graph_allocations_per_update(100);
    eprintln!("graph allocations per update: 2 {few}, 40 {many}, 100 {crowd}");
    assert!(
        many <= few + 1,
        "allocations grow with the number of graph animators: {few} -> {many}"
    );
    assert!(many <= 2, "{many} allocations per update");
    assert!(crowd <= 3, "{crowd} allocations per update");
}
