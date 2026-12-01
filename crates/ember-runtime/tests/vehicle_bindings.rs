//! Bindings added for vehicle games: voice pitch/position control, spatial
//! loops, the camera `fov` property and the mesh `cast_shadows` flag —
//! behaviour and error paths.

use std::sync::Arc;

use ember_runtime::audio::{Audio, VoiceId};
use ember_runtime::core::assets::AssetSource;
use ember_runtime::core::pak::{PakAssetSource, PakWriter};
use ember_runtime::core::project::SimulationSettings;
use ember_runtime::core::scene::{SceneFile, SceneSettings};
use ember_runtime::core::{Camera, EntityId, MeshRenderer, Script, World};
use ember_runtime::{LogLevel, Simulation};

const DT: f64 = 1.0 / 60.0;

/// A mono 16-bit PCM WAV with a 440 Hz tone.
fn wav(seconds: f32) -> Vec<u8> {
    let rate = 8000u32;
    let samples = (seconds * rate as f32) as u32;
    let mut b = Vec::new();
    b.extend_from_slice(b"RIFF");
    b.extend_from_slice(&(36 + samples * 2).to_le_bytes());
    b.extend_from_slice(b"WAVEfmt ");
    b.extend_from_slice(&16u32.to_le_bytes());
    b.extend_from_slice(&1u16.to_le_bytes());
    b.extend_from_slice(&1u16.to_le_bytes());
    b.extend_from_slice(&rate.to_le_bytes());
    b.extend_from_slice(&(rate * 2).to_le_bytes());
    b.extend_from_slice(&2u16.to_le_bytes());
    b.extend_from_slice(&16u16.to_le_bytes());
    b.extend_from_slice(b"data");
    b.extend_from_slice(&(samples * 2).to_le_bytes());
    for i in 0..samples {
        let t = i as f32 / rate as f32;
        let s = ((t * 440.0 * std::f32::consts::TAU).sin() * 8000.0) as i16;
        b.extend_from_slice(&s.to_le_bytes());
    }
    b
}

fn run(source: &str, build: impl FnOnce(&mut World) -> EntityId) -> (Simulation, EntityId) {
    let mut w = World::new();
    let id = build(&mut w);
    let scene = SceneFile::from_world(&w, "Test", SceneSettings::default());
    let mut pak = PakWriter::new();
    pak.add("scripts/t.spk", source.as_bytes().to_vec())
        .unwrap();
    pak.add("loop.wav", wav(0.5)).unwrap();
    let assets: Arc<dyn AssetSource> =
        Arc::new(PakAssetSource::from_bytes(pak.to_bytes()).unwrap());
    let mut sim = Simulation::new(
        &scene,
        assets,
        Audio::silent(),
        &SimulationSettings::default(),
    )
    .unwrap();
    sim.step_frames(2, DT);
    (sim, id)
}

fn scripted(w: &mut World, name: &str) -> EntityId {
    let id = w.spawn_named(name);
    w.insert(id, Script::new("scripts/t.spk")).unwrap();
    id
}

fn errors(sim: &Simulation) -> Vec<String> {
    sim.state
        .log
        .entries()
        .filter(|e| e.level == LogLevel::Error)
        .map(|e| e.message.clone())
        .collect()
}

#[test]
fn voice_pitch_and_position_follow_the_script() {
    let src = r#"
        export var voice: int = -1
        export var frames: int = 0
        fn on_start() {
            voice = audio.play_looped_at("loop.wav", vec3(1, 0, 0), 0.6)
        }
        fn on_update(dt: float) {
            frames += 1
            audio.set_pitch(voice, 1.0 + float(frames) * 0.25)
            audio.set_position(voice, vec3(float(frames), 0, 0))
        }
    "#;
    let (sim, id) = run(src, |w| scripted(w, "Car"));
    assert!(errors(&sim).is_empty(), "{:?}", errors(&sim));
    let voice = sim
        .state
        .script_export(id, "voice")
        .unwrap()
        .as_int()
        .unwrap();
    let v = VoiceId(u64::try_from(voice).unwrap());
    assert!(sim.state.audio.is_playing(v), "the loop keeps playing");
    assert_eq!(
        sim.state.audio.voice_pitch(v),
        Some(1.5),
        "two frames of pitch ramp"
    );
}

#[test]
fn voice_bindings_reject_bad_arguments() {
    for (call, message) in [
        ("audio.set_pitch(v, 0.0)", "pitch must be > 0"),
        ("audio.set_pitch(v, -2.0)", "pitch must be > 0"),
        ("audio.set_pitch(v, 0.0 / 0.0)", "must be finite"),
        (
            "audio.set_position(v, vec3(0.0 / 0.0, 0, 0))",
            "must be finite",
        ),
        (
            "audio.play_looped_at(\"loop.wav\", vec3(1.0 / 0.0, 0, 0), 1.0)",
            "must be finite",
        ),
        (
            "audio.play_looped_at(\"missing.wav\", vec3(0, 0, 0), 1.0)",
            "missing.wav",
        ),
        ("audio.set_pitch(-1, 1.0)", "invalid voice id"),
    ] {
        let src = format!(
            "fn on_start() {{\n let v = audio.play_looped_at(\"loop.wav\", vec3(0, 0, 0), 1.0)\n {call}\n}}"
        );
        let (sim, _) = run(&src, |w| scripted(w, "Car"));
        let errs = errors(&sim);
        assert!(
            errs.iter().any(|e| e.contains(message)),
            "`{call}` should fail with `{message}`, got {errs:?}"
        );
    }
    // Unknown (finished) voices are ignored rather than failing the hook.
    let (sim, _) = run(
        "fn on_start() { audio.set_pitch(12345, 2.0)\n audio.set_position(12345, vec3(1, 2, 3)) }",
        |w| scripted(w, "Car"),
    );
    assert!(errors(&sim).is_empty(), "{:?}", errors(&sim));
}

#[test]
fn camera_fov_property_reads_writes_and_clamps() {
    let src = r#"
        export var before: float = 0.0
        export var wide: float = 0.0
        fn on_start() {
            before = self.fov
            self.fov = 500.0
            wide = self.fov
            self.fov = 72.5
        }
    "#;
    let (sim, id) = run(src, |w| {
        let id = scripted(w, "Cam");
        w.insert(
            id,
            Camera {
                fov_y_degrees: 55.0,
                ..Camera::default()
            },
        )
        .unwrap();
        id
    });
    assert!(errors(&sim).is_empty(), "{:?}", errors(&sim));
    let get = |n: &str| sim.state.script_export(id, n).unwrap().as_float().unwrap();
    assert_eq!(get("before"), 55.0);
    assert_eq!(get("wide"), 170.0, "clamped to the maximum");
    assert_eq!(
        sim.state.world.get::<Camera>(id).unwrap().fov_y_degrees,
        72.5
    );

    // Entities without a camera report a clear error.
    let (sim, _) = run("fn on_start() { self.fov = 70.0 }", |w| {
        scripted(w, "NoCam")
    });
    assert!(
        errors(&sim).iter().any(|e| e.contains("has no camera")),
        "{:?}",
        errors(&sim)
    );
    let (sim, _) = run("fn on_start() { let f = self.fov }", |w| {
        scripted(w, "NoCam")
    });
    assert!(errors(&sim).iter().any(|e| e.contains("has no camera")));
}

#[test]
fn cast_shadows_property_toggles_the_mesh_flag() {
    let src = r#"
        export var spawned: entity
        fn on_start() {
            spawned = world.spawn_primitive("cube", vec3(0, 0, 0))
            spawned.cast_shadows = false
        }
    "#;
    let (sim, id) = run(src, |w| scripted(w, "Builder"));
    assert!(errors(&sim).is_empty(), "{:?}", errors(&sim));
    let spawned = EntityId(
        sim.state
            .script_export(id, "spawned")
            .unwrap()
            .as_entity()
            .unwrap(),
    );
    assert!(
        !sim.state
            .world
            .get::<MeshRenderer>(spawned)
            .unwrap()
            .cast_shadows
    );
    // No mesh: error, not a silent no-op.
    let (sim, _) = run("fn on_start() { self.cast_shadows = true }", |w| {
        scripted(w, "Empty")
    });
    assert!(errors(&sim).iter().any(|e| e.contains("no mesh_renderer")));
}
