//! Script timing in the frame profiler: every hook call is a span named
//! `path::hook` under the frame's `scripts` scope; deep profiling adds the
//! functions each hook called, nested by call depth (imports keep their
//! file); a hot reload is attributed to the new code; nothing is recorded
//! without a capture. One test: the profiler is process-global.

use std::sync::Arc;

use ember_runtime::Simulation;
use ember_runtime::audio::Audio;
use ember_runtime::core::assets::AssetSource;
use ember_runtime::core::pak::{PakAssetSource, PakWriter};
use ember_runtime::core::profiler;
use ember_runtime::core::project::SimulationSettings;
use ember_runtime::core::scene::{SceneFile, SceneSettings};
use ember_runtime::core::{Script, World};

const DT: f64 = 1.0 / 60.0;

const MAIN: &str = "import \"scripts/util.spk\"
export var total: int = 0
fn helper(n: int) -> int {
    var s = 0
    for i in 0..n {
        s += util.leaf(i)
    }
    return s
}
fn on_update(dt: float) {
    total += helper(4)
}
";

const UTIL: &str = "fn leaf(i: int) -> int {
    return i * 2
}
";

fn sim() -> Simulation {
    let mut w = PakWriter::new();
    for (p, text) in [("scripts/main.spk", MAIN), ("scripts/util.spk", UTIL)] {
        w.add(p, text.as_bytes().to_vec()).unwrap();
    }
    let assets: Arc<dyn AssetSource> = Arc::new(PakAssetSource::from_bytes(w.to_bytes()).unwrap());
    let mut world = World::new();
    let id = world.spawn_named("Runner");
    world.insert(id, Script::new("scripts/main.spk")).unwrap();
    let scene = SceneFile::from_world(&world, "Test", SceneSettings::default());
    Simulation::new(
        &scene,
        assets,
        Audio::silent(),
        &SimulationSettings::default(),
    )
    .unwrap()
}

/// (name, depth) of the spans of every frame of a capture.
fn spans(capture: &profiler::Capture) -> Vec<(&'static str, u16)> {
    capture
        .frames()
        .iter()
        .flat_map(|f| f.spans.iter().map(|s| (s.name, s.depth)))
        .collect()
}

fn depth_of(spans: &[(&'static str, u16)], name: &str) -> Option<u16> {
    spans.iter().find(|(n, _)| *n == name).map(|s| s.1)
}

#[test]
fn hooks_and_their_functions_are_profiled() {
    let mut s = sim();
    s.step_frames(2, DT);

    // Hook spans only.
    profiler::start(100);
    profiler::set_deep(false);
    s.step_frames(3, DT);
    profiler::end_frame();
    let capture = profiler::stop().unwrap();
    let all = spans(&capture);
    let scripts = depth_of(&all, "scripts").expect("the scripts scope");
    let hook = depth_of(&all, "scripts/main.spk::on_update").expect("a hook span");
    assert!(hook > scripts, "{all:?}");
    assert!(
        depth_of(&all, "scripts/main.spk::helper").is_none(),
        "not deep"
    );

    // Deep: the functions, nested by call depth, imports in their file.
    profiler::start(100);
    profiler::set_deep(true);
    s.step_frames(2, DT);
    profiler::end_frame();
    let capture = profiler::stop().unwrap();
    profiler::set_deep(false);
    let all = spans(&capture);
    let hook = depth_of(&all, "scripts/main.spk::on_update").unwrap();
    assert_eq!(
        depth_of(&all, "scripts/main.spk::helper"),
        Some(hook + 1),
        "{all:?}"
    );
    let leaf = all
        .iter()
        .find(|(n, _)| n.starts_with("scripts/util.spk::") && n.ends_with("leaf"))
        .unwrap_or_else(|| panic!("{all:?}"));
    assert_eq!(leaf.1, hook + 2);
    let leaves = all.iter().filter(|(n, _)| *n == leaf.0).count();
    assert_eq!(leaves, 8, "4 per frame, 2 frames");
    // Each nested span lies inside a call of its hook (both simulation
    // frames ended in one profiler frame here).
    for f in capture.frames() {
        let hooks: Vec<_> = f
            .spans
            .iter()
            .filter(|s| s.name == "scripts/main.spk::on_update")
            .collect();
        for c in f
            .spans
            .iter()
            .filter(|s| s.depth > hook && s.name.starts_with("scripts/"))
        {
            assert!(
                hooks.iter().any(|h| c.start_us + 1e-3 >= h.start_us
                    && c.start_us + c.dur_us <= h.start_us + h.dur_us + 1e-3),
                "{c:?} outside {hooks:?}"
            );
        }
    }
    // Deep timing does not change what scripts compute: 12 per frame.
    let id = s.state.world.find_by_name("Runner").unwrap();
    let total = s.state.script_export(id, "total").and_then(|v| v.as_int());
    assert_eq!(total, Some(12 * 7));

    // A hot reload renames the helper: the new name is what is profiled.
    let renamed = MAIN.replace("helper", "sum_leaves");
    assert_eq!(s.hot_reload("scripts/main.spk", &renamed).unwrap(), 1);
    profiler::start(100);
    profiler::set_deep(true);
    s.step_frames(1, DT);
    profiler::end_frame();
    let capture = profiler::stop().unwrap();
    profiler::set_deep(false);
    let all = spans(&capture);
    assert!(
        depth_of(&all, "scripts/main.spk::sum_leaves").is_some(),
        "{all:?}"
    );
    assert!(depth_of(&all, "scripts/main.spk::helper").is_none());

    // Without a capture nothing is recorded and deep timing is off again.
    profiler::set_deep(true);
    s.step_frames(1, DT);
    profiler::set_deep(false);
    assert_eq!(profiler::frames_recorded(), 0);
    assert!(!s.scripts().is_call_profiling());
}
