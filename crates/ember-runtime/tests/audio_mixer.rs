//! The audio mixer, voice management, streaming, clip memory and 3D audio
//! as games use them: through Spark scripts, scene components, the project
//! manifest and the simulation's pause and scene-change paths.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use ember_runtime::audio::{Audio, VoiceId};
use ember_runtime::core::assets::{AssetSource, FsAssetSource};
use ember_runtime::core::glam::Vec3;
use ember_runtime::core::project::SimulationSettings;
use ember_runtime::core::scene::{SceneFile, SceneSettings};
use ember_runtime::core::{
    AudioBusSettings, AudioEffectSettings, AudioListener, AudioProjectSettings, AudioRolloff,
    AudioSource, Camera, EntityId, Script, Transform, World,
};
use ember_runtime::spark::Value;
use ember_runtime::{LogLevel, Simulation};

const DT: f64 = 1.0 / 60.0;

/// A mono 16-bit PCM WAV with a 440 Hz tone.
fn wav(seconds: f32, rate: u32) -> Vec<u8> {
    let samples = (seconds * rate as f32) as u32;
    let mut b = Vec::with_capacity(44 + samples as usize * 2);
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

/// A temporary project directory with a script and a few sounds.
struct Project {
    dir: tempfile::TempDir,
}

impl Project {
    fn new(script: &str) -> Self {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        std::fs::create_dir_all(root.join("scripts")).unwrap();
        std::fs::create_dir_all(root.join("sfx")).unwrap();
        std::fs::write(root.join("scripts/t.spk"), script).unwrap();
        std::fs::write(root.join("sfx/shot.wav"), wav(0.3, 8000)).unwrap();
        std::fs::write(root.join("sfx/loop.wav"), wav(2.0, 8000)).unwrap();
        // Long enough to be streamed automatically (and from the file).
        std::fs::write(root.join("sfx/music.wav"), wav(30.0, 8000)).unwrap();
        Self { dir }
    }

    fn root(&self) -> &Path {
        self.dir.path()
    }

    fn assets(&self) -> Arc<dyn AssetSource> {
        Arc::new(FsAssetSource::new(self.root()))
    }

    fn write(&self, path: &str, text: &str) -> PathBuf {
        let p = self.root().join(path);
        std::fs::write(&p, text).unwrap();
        p
    }
}

fn listener(w: &mut World) -> EntityId {
    let cam = w.spawn_named("Camera");
    w.insert(cam, Camera::default()).unwrap();
    w.insert(cam, AudioListener::default()).unwrap();
    cam
}

fn scripted(w: &mut World) -> EntityId {
    let id = w.spawn_named("Script");
    w.insert(id, Script::new("scripts/t.spk")).unwrap();
    id
}

fn sim_for(project: &Project, world: &World, audio: &AudioProjectSettings) -> Simulation {
    let scene = SceneFile::from_world(world, "Test", SceneSettings::default());
    let mut sim = Simulation::new(
        &scene,
        project.assets(),
        Audio::silent(),
        &SimulationSettings::default(),
    )
    .unwrap();
    sim.configure_audio(audio);
    sim
}

fn errors(sim: &Simulation) -> Vec<String> {
    sim.state
        .log
        .entries()
        .filter(|e| e.level == LogLevel::Error)
        .map(|e| e.message.clone())
        .collect()
}

fn export(sim: &Simulation, id: EntityId, name: &str) -> Value {
    sim.state
        .script_export(id, name)
        .unwrap_or_else(|| panic!("no export {name}"))
}

fn voice(sim: &Simulation, id: EntityId, name: &str) -> VoiceId {
    VoiceId(export(sim, id, name).as_int().unwrap() as u64)
}

#[test]
fn bus_volumes_from_manifest_and_scripts_multiply_voice_volume() {
    let project = Project::new(
        r#"
        export var v: int = -1
        fn on_start() {
            v = audio.play_looped_on("sfx/loop.wav", "steps", 0.8)
            audio.set_bus_volume("sfx", 0.5)
        }
        "#,
    );
    let mut w = World::new();
    listener(&mut w);
    let id = scripted(&mut w);
    let settings = AudioProjectSettings {
        buses: vec![AudioBusSettings {
            name: "steps".into(),
            parent: "sfx".into(),
            volume_db: Some(-6.0206),
            ..AudioBusSettings::default()
        }],
        ..AudioProjectSettings::default()
    };
    let mut sim = sim_for(&project, &w, &settings);
    sim.step_frames(2, DT);
    assert!(errors(&sim).is_empty(), "{:?}", errors(&sim));
    let v = voice(&sim, id, "v");
    let state = sim.audio_state();
    let info = state.voices.iter().find(|x| x.id == v.0).unwrap();
    assert_eq!(info.bus, "steps");
    // 0.8 (voice) × 0.5 (steps, -6 dB) × 0.5 (sfx) × 1 (master, listener)
    assert!(
        (info.output_gain - 0.2).abs() < 1e-3,
        "{}",
        info.output_gain
    );
    let steps = state.buses.iter().find(|b| b.name == "steps").unwrap();
    assert_eq!(steps.parent.as_deref(), Some("sfx"));
    assert!((steps.output_gain - 0.25).abs() < 1e-3);
}

#[test]
fn time_scale_zero_and_host_pause_freeze_game_audio_in_place() {
    let project = Project::new(
        r#"
        export var gameplay: int = -1
        export var menu: int = -1
        export var pause_at: int = -1
        fn on_start() {
            gameplay = audio.play_looped_on("sfx/loop.wav", "sfx", 1.0)
            menu = audio.play_looped_on("sfx/loop.wav", "ui", 1.0)
        }
        fn on_update(dt: float) {
            if time.frame() == pause_at { time.set_scale(0.0) }
            if time.frame() == pause_at + 30 { time.set_scale(1.0) }
        }
        "#,
    );
    let mut w = World::new();
    listener(&mut w);
    let id = scripted(&mut w);
    let mut sim = sim_for(&project, &w, &AudioProjectSettings::default());
    sim.step_frames(1, DT);
    assert!(errors(&sim).is_empty(), "{:?}", errors(&sim));
    sim.state
        .set_script_export(id, "pause_at", Value::Int(10))
        .unwrap();
    let game = voice(&sim, id, "gameplay");
    let menu = voice(&sim, id, "menu");
    let pos = |sim: &Simulation, v: VoiceId| sim.state.audio.voice_playback_position(v).unwrap();

    sim.step_frames(9, DT); // frame 10 sets the scale to 0 at its end
    let frozen = pos(&sim, game);
    let menu_before = pos(&sim, menu);
    sim.step_frames(20, DT);
    assert!(sim.state.audio.is_game_paused());
    assert_eq!(pos(&sim, game), frozen, "game audio is frozen");
    assert!(pos(&sim, menu) > menu_before, "the ui bus keeps playing");
    sim.step_frames(10, DT); // the script restores the scale at frame 40
    assert!(!sim.state.audio.is_game_paused());
    let resumed = pos(&sim, game);
    assert!(
        resumed > frozen && resumed - frozen < 0.1,
        "resumed in place: {frozen} -> {resumed}"
    );

    // The editor's pause (host pause) does the same, also while stepping.
    let before = pos(&sim, game);
    sim.set_paused(true);
    assert!(sim.is_paused());
    assert!(sim.state.audio.is_game_paused(), "applies immediately");
    sim.step_frames(30, DT);
    assert_eq!(pos(&sim, game), before);
    sim.set_paused(false);
    sim.step_frames(6, DT);
    assert!((pos(&sim, game) - (before + 0.1)).abs() < 1e-3);
    // Leaving play mode silences everything, persistent voices included.
    sim.state.audio.set_voice_persistent(game, true);
    sim.state.audio.stop_all();
    assert_eq!(sim.state.audio.voice_count(), 0);
}

#[test]
fn two_sounds_on_one_entity_are_tracked_and_stoppable() {
    let project = Project::new(
        r#"
        export var a: int = -1
        export var b: int = -1
        export var count: int = 0
        export var after_stop: int = -1
        fn on_start() {
            a = self.play_clip("sfx/loop.wav")
            b = self.play_clip("sfx/shot.wav")
            count = self.sound_count()
        }
        fn on_update(dt: float) {
            if time.frame() == 3 {
                self.stop_sound()
                after_stop = self.sound_count()
            }
        }
        "#,
    );
    let mut w = World::new();
    listener(&mut w);
    let id = scripted(&mut w);
    let mut sim = sim_for(&project, &w, &AudioProjectSettings::default());
    sim.step_frames(2, DT);
    assert_eq!(export(&sim, id, "count"), Value::Int(2));
    let (a, b) = (voice(&sim, id, "a"), voice(&sim, id, "b"));
    assert!(sim.state.audio.is_playing(a) && sim.state.audio.is_playing(b));
    assert_eq!(sim.audio_state().voices[0].owner, Some(id.0));
    sim.step_frames(1, DT);
    assert_eq!(export(&sim, id, "after_stop"), Value::Int(0));
    assert!(!sim.state.audio.is_playing(a), "first sound stopped");
    assert!(!sim.state.audio.is_playing(b), "second sound stopped");
}

#[test]
fn entity_voices_follow_the_entity_and_survive_or_stop_on_destroy() {
    let project = Project::new(
        r#"
        export var loop_voice: int = -1
        export var shot_voice: int = -1
        fn on_start() {
            loop_voice = self.play_clip("sfx/loop.wav")
            shot_voice = self.play_clip("sfx/shot.wav")
        }
        "#,
    );
    let mut w = World::new();
    listener(&mut w);
    let id = scripted(&mut w);
    w.insert(id, Transform::from_translation(Vec3::new(3.0, 0.0, 0.0)))
        .unwrap();
    // The source's settings apply to clips played from the entity.
    w.insert(
        id,
        AudioSource {
            bus: "voice".into(),
            priority: 7,
            rolloff: AudioRolloff::Linear,
            max_distance: 100.0,
            ..AudioSource::default()
        },
    )
    .unwrap();
    let mut sim = sim_for(&project, &w, &AudioProjectSettings::default());
    sim.step_frames(1, DT);
    let looped = voice(&sim, id, "loop_voice");
    let shot = voice(&sim, id, "shot_voice");
    assert_eq!(sim.state.audio.voice_bus(looped), Some("voice"));
    assert_eq!(sim.state.audio.voice_priority(looped), Some(7));
    assert_eq!(
        sim.state.audio.voice_looping(looped),
        Some(false),
        "clips are one-shots"
    );

    sim.state
        .world
        .insert(id, Transform::from_translation(Vec3::new(-5.0, 2.0, 1.0)))
        .unwrap();
    sim.step_frames(1, DT);
    assert_eq!(
        sim.state.audio.voice_position(shot),
        Some(Vec3::new(-5.0, 2.0, 1.0)),
        "voices follow their entity"
    );
    let removed = sim.destroy_now(id);
    assert_eq!(removed, vec![id]);
    assert!(
        sim.state.audio.is_playing(shot),
        "a one-shot keeps playing after its entity is gone"
    );
    assert_eq!(
        sim.audio_state()
            .voices
            .iter()
            .find(|v| v.id == shot.0)
            .unwrap()
            .owner,
        None
    );
    sim.step_frames(30, DT);
    assert!(!sim.state.audio.is_playing(shot), "and then finishes");
}

#[test]
fn destroying_an_entity_stops_its_looping_source() {
    let mut w = World::new();
    listener(&mut w);
    let e = w.spawn_named("Engine");
    w.insert(
        e,
        AudioSource {
            path: "sfx/loop.wav".into(),
            looping: true,
            play_on_start: true,
            bus: "sfx".into(),
            fade_in: 0.5,
            ..AudioSource::default()
        },
    )
    .unwrap();
    let project = Project::new("fn on_start() {}");
    let mut sim = sim_for(&project, &w, &AudioProjectSettings::default());
    sim.step_frames(1, DT);
    let state = sim.audio_state();
    assert_eq!(state.voices.len(), 1);
    assert!(state.voices[0].looping);
    assert_eq!(state.voices[0].owner, Some(e.0));
    assert!(state.voices[0].volume < 0.5, "fading in");
    let v = VoiceId(state.voices[0].id);
    sim.destroy_now(e);
    assert!(
        !sim.state.audio.is_playing(v),
        "the loop stops with its entity"
    );
}

#[test]
fn voice_stealing_respects_priority_then_age_from_scripts() {
    let project = Project::new(
        r#"
        export var low_old: int = -1
        export var low_new: int = -1
        export var high: int = -1
        export var newest: int = -1
        fn on_start() {
            low_old = audio.play_looped_on("sfx/loop.wav", "sfx", 1.0)
            audio.set_priority(low_old, -10)
            high = audio.play_looped_on("sfx/loop.wav", "sfx", 1.0)
            audio.set_priority(high, 100)
            low_new = audio.play_looped_on("sfx/loop.wav", "sfx", 1.0)
            audio.set_priority(low_new, -10)
            var i = 0
            while i < 5 {
                audio.play_looped_on("sfx/loop.wav", "sfx", 1.0)
                i += 1
            }
            newest = audio.play_on("sfx/shot.wav", "sfx")
        }
        "#,
    );
    let mut w = World::new();
    listener(&mut w);
    let id = scripted(&mut w);
    let settings = AudioProjectSettings {
        max_voices: 8,
        ..AudioProjectSettings::default()
    };
    let mut sim = sim_for(&project, &w, &settings);
    sim.step_frames(1, DT);
    assert!(errors(&sim).is_empty(), "{:?}", errors(&sim));
    let a = &sim.state.audio;
    let low_old = voice(&sim, id, "low_old");
    assert!(
        a.is_virtual(low_old) && a.is_playing(low_old),
        "lowest priority, oldest loses its slot first (and waits virtual)"
    );
    assert!(a.is_playing(voice(&sim, id, "low_new")));
    assert!(a.is_playing(voice(&sim, id, "high")));
    assert!(a.is_playing(voice(&sim, id, "newest")));
    assert_eq!(a.audible_voice_count(), 8);
    assert_eq!(a.stolen_voice_count(), 1);
}

#[test]
fn music_streams_from_the_file_with_bounded_memory() {
    let project = Project::new(
        r#"
        export var m: int = -1
        export var streamed: bool = false
        fn on_start() {
            m = audio.play_music("sfx/music.wav")
            streamed = audio.is_streamed("sfx/music.wav")
        }
        "#,
    );
    let mut w = World::new();
    listener(&mut w);
    let id = scripted(&mut w);
    let mut sim = sim_for(&project, &w, &AudioProjectSettings::default());
    sim.step_frames(120, DT);
    assert!(errors(&sim).is_empty(), "{:?}", errors(&sim));
    assert_eq!(export(&sim, id, "streamed"), Value::Bool(true));
    let m = voice(&sim, id, "m");
    let state = sim.audio_state();
    let clip = state
        .clips
        .iter()
        .find(|c| c.path == "sfx/music.wav")
        .unwrap();
    assert!(clip.streamed);
    assert_eq!(clip.resident_bytes, 0, "streamed straight from disk");
    // 30 s at 8 kHz would be 1.9 MB of decoded frames.
    assert_eq!(
        state.stats.resident_bytes,
        ember_runtime::audio::AudioFormat::Wav.stream_bytes(),
        "one stream's buffers, no decoded data"
    );
    assert!(state.stats.resident_bytes < 1_000_000);
    assert!((sim.state.audio.voice_playback_position(m).unwrap() - 2.0).abs() < 0.02);
    assert_eq!(state.music, Some(m.0));
}

#[test]
fn scene_change_unloads_clips_except_those_still_playing() {
    let project = Project::new(
        r#"
        export var music: int = -1
        fn on_start() {
            if music < 0 {
                music = audio.play_music("sfx/music.wav")
                audio.play_looped_on("sfx/loop.wav", "sfx", 1.0)
                audio.preload("sfx/shot.wav")
            }
        }
        "#,
    );
    let mut w = World::new();
    listener(&mut w);
    let id = scripted(&mut w);
    let mut sim = sim_for(&project, &w, &AudioProjectSettings::default());
    sim.step_frames(2, DT);
    let music = voice(&sim, id, "music");
    let loaded = sim.state.audio.loaded_clips();
    assert_eq!(
        loaded,
        vec!["sfx/loop.wav", "sfx/music.wav", "sfx/shot.wav"]
    );

    // Next level: an empty scene.
    let next = SceneFile::from_world(&World::new(), "Next", SceneSettings::default());
    sim.load_scene(&next).unwrap();
    sim.step_frames(1, DT);
    assert!(sim.state.audio.is_playing(music), "music carries over");
    assert_eq!(sim.state.audio.voice_count(), 1, "scene sounds stopped");
    assert_eq!(
        sim.state.audio.loaded_clips(),
        vec!["sfx/music.wav"],
        "only the clip still playing stays cached"
    );
    assert!(
        !sim.state
            .log
            .entries()
            .any(|e| e.message.contains("unloaded")),
        "routine unloads are not logged to the game console"
    );
}

#[test]
fn invalid_script_input_raises_errors_and_never_panics() {
    for (call, message) in [
        ("audio.set_volume(v, 0.0 / 0.0)", "volume must be finite"),
        ("audio.set_master_volume(1.0 / 0.0)", "must be finite"),
        ("audio.set_master_volume(-1.0)", "must be >= 0"),
        (
            "audio.play_on(\"sfx/shot.wav\", \"nope\")",
            "unknown audio bus `nope`",
        ),
        ("audio.set_bus_volume(\"nope\", 1.0)", "unknown audio bus"),
        ("audio.set_bus_volume(\"sfx\", 0.0 / 0.0)", "must be finite"),
        ("audio.set_bus_volume(\"sfx\", -1.0)", "must be >= 0"),
        (
            "audio.set_bus_volume_db(\"sfx\", 0.0 / 0.0)",
            "must be finite",
        ),
        (
            "audio.fade_bus(\"sfx\", 1.0, -2.0)",
            "fade time must be >= 0",
        ),
        (
            "audio.play_on(\"sfx/missing.wav\", \"sfx\")",
            "sfx/missing.wav",
        ),
        ("audio.play_music(\"sfx/missing.wav\")", "sfx/missing.wav"),
        (
            "audio.play_on(\"../outside.wav\", \"sfx\")",
            "invalid asset path",
        ),
        (
            "audio.add_effect(\"sfx\", \"chorus\")",
            "unknown audio effect `chorus`",
        ),
        (
            "audio.set_effect_param(\"sfx\", \"reverb\", \"size\", 1.0)",
            "no parameter `size`",
        ),
        (
            "audio.set_effect_param(\"sfx\", \"reverb\", \"mix\", 0.0 / 0.0)",
            "must be finite",
        ),
        ("audio.stop_fade(v, 0.0 / 0.0)", "must be finite"),
        ("audio.fade_to(v, -1.0, 1.0)", "volume must be >= 0"),
        (
            "audio.crossfade_music(\"sfx/music.wav\", -1.0)",
            "crossfade time must be >= 0",
        ),
        (
            "audio.set_attenuation(v, \"cubic\", 1.0, 2.0)",
            "unknown rolloff",
        ),
        (
            "audio.set_attenuation(v, \"linear\", 5.0, 2.0)",
            "0 < min < max",
        ),
        ("audio.set_cone(v, 90.0, 180.0, 0.5)", "is not spatial"),
        ("audio.set_doppler(v, -1.0)", "doppler factor"),
        (
            "audio.set_direction(v, vec3(0.0 / 0.0, 0, 0))",
            "must be finite",
        ),
        (
            "audio.set_max_instances(\"sfx/shot.wav\", -3)",
            "max instances",
        ),
        ("self.play_clip(\"sfx/missing.wav\")", "sfx/missing.wav"),
        ("self.stop_sound_fade(-1.0)", "must be >= 0"),
        ("self.play_sound()", "has no audio_source"),
        ("audio.position(-1)", "invalid voice id"),
    ] {
        let src = format!(
            "fn on_start() {{\n let v = audio.play_looped_on(\"sfx/loop.wav\", \"sfx\", 1.0)\n {call}\n}}"
        );
        let project = Project::new(&src);
        let mut w = World::new();
        listener(&mut w);
        scripted(&mut w);
        let mut sim = sim_for(&project, &w, &AudioProjectSettings::default());
        sim.step_frames(2, DT);
        let errs = errors(&sim);
        assert!(
            errs.iter().any(|e| e.contains(message)),
            "`{call}` should fail with `{message}`, got {errs:?}"
        );
    }
}

#[test]
fn invalid_manifest_audio_is_reported_not_fatal() {
    let project = Project::new("fn on_start() { audio.play_on(\"sfx/shot.wav\", \"amb\") }");
    let mut w = World::new();
    listener(&mut w);
    scripted(&mut w);
    let settings = AudioProjectSettings {
        max_voices: 2,
        stream_min_seconds: -1.0,
        max_streams: 0,
        buses: vec![
            AudioBusSettings {
                name: "amb".into(),
                parent: "nowhere".into(),
                effects: vec![AudioEffectSettings {
                    kind: "phaser".into(),
                    ..AudioEffectSettings::default()
                }],
                ..AudioBusSettings::default()
            },
            AudioBusSettings {
                name: "NOT valid".into(),
                ..AudioBusSettings::default()
            },
            AudioBusSettings {
                name: "nan".into(),
                volume_db: Some(f32::NAN),
                ..AudioBusSettings::default()
            },
        ],
    };
    let mut sim = sim_for(&project, &w, &settings);
    sim.step_frames(1, DT);
    let warnings: Vec<String> = sim
        .state
        .log
        .entries()
        .filter(|e| e.level == LogLevel::Warn && e.source == "audio")
        .map(|e| e.message.clone())
        .collect();
    for needle in [
        "max_voices",
        "max_streams",
        "stream_min_seconds",
        "nowhere",
        "phaser",
        "NOT valid",
        "`nan`",
    ] {
        assert!(
            warnings.iter().any(|w| w.contains(needle)),
            "{needle}: {warnings:?}"
        );
    }
    assert!(
        errors(&sim).is_empty(),
        "the game still runs: {:?}",
        errors(&sim)
    );
    assert_eq!(sim.state.audio.max_voices(), 8);
    assert_eq!(sim.state.audio.voice_bus(VoiceId(1)), Some("amb"));
}

#[test]
fn doppler_follows_entity_motion() {
    let project = Project::new(
        r#"
        fn on_update(dt: float) {
            self.position += vec3(0, 0, 30.0 * dt)
        }
        "#,
    );
    let mut w = World::new();
    let cam = listener(&mut w);
    w.insert(cam, Transform::from_translation(Vec3::ZERO))
        .unwrap();
    let car = scripted(&mut w);
    w.insert(car, Transform::from_translation(Vec3::new(0.0, 0.0, -60.0)))
        .unwrap();
    w.insert(
        car,
        AudioSource {
            path: "sfx/loop.wav".into(),
            looping: true,
            play_on_start: true,
            doppler: 1.0,
            max_distance: 500.0,
            ..AudioSource::default()
        },
    )
    .unwrap();
    let mut sim = sim_for(&project, &w, &AudioProjectSettings::default());
    sim.step_frames(30, DT);
    let state = sim.audio_state();
    let v = &state.voices[0];
    let ratio = v.doppler_ratio.unwrap();
    let expected = 343.0 / (343.0 - 30.0);
    assert!((ratio - expected).abs() < 0.01, "{ratio} vs {expected}");
    assert!((v.rate - expected).abs() < 0.01);
    assert!(v.spatial_gain.unwrap() > 0.0 && v.spatial_gain.unwrap() < 1.0);
}

/// Every audio binding of `bindings_audio.rs` is documented and exercised by
/// the sandbox API test.
#[test]
fn every_audio_binding_is_documented_and_checked() {
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let src = std::fs::read_to_string(root.join("src/bindings_audio.rs")).unwrap();
    let docs = std::fs::read_to_string(root.join("../../docs/scripting-api.md")).unwrap();
    let api_test =
        std::fs::read_to_string(root.join("../../projects/sandbox/scripts/api_test.spk")).unwrap();
    let mut names = Vec::new();
    let mut rest = src.as_str();
    while let Some(i) = rest.find("\"audio\",") {
        rest = &rest[i + 8..];
        let start = rest.find('"').unwrap() + 1;
        let end = start + rest[start..].find('"').unwrap();
        names.push(format!("audio.{}(", &rest[start..end]));
    }
    assert!(names.len() >= 45, "found only {names:?}");
    // Entity methods: documented in the entity table, called as `e.name(`.
    for method in ["play_clip", "stop_sound_fade", "sound_count"] {
        assert!(
            docs.contains(&format!("| `{method}(")),
            "docs/scripting-api.md lacks entity method `{method}`"
        );
        assert!(
            api_test.contains(&format!(".{method}(")),
            "api_test.spk lacks entity method `{method}`"
        );
    }
    for name in &names {
        assert!(
            docs.contains(name.as_str()),
            "docs/scripting-api.md lacks `{name}`"
        );
        assert!(
            api_test.contains(name.as_str()),
            "api_test.spk lacks `{name}`"
        );
    }
}

#[test]
fn project_file_written_by_hand_round_trips() {
    let project = Project::new("fn on_start() {}");
    let path = project.write(
        "ember.project.ron",
        r#"(name: "T", audio: (buses: [(name: "amb", effects: [(kind: "delay")])]))"#,
    );
    let manifest =
        ember_runtime::core::project::ProjectManifest::load(path.parent().unwrap()).unwrap();
    assert_eq!(manifest.audio.buses[0].name, "amb");
    assert_eq!(manifest.audio.max_voices, 256);
    let text = manifest.to_ron().unwrap();
    assert!(text.contains("audio"), "{text}");
}

#[test]
fn play_sound_restarts_its_clip_and_returns_the_voice() {
    // Calling play_sound every frame (common in older scripts) must not
    // stack voices: it restarts the source's clip, as it always did.
    let project = Project::new(
        r#"
        export var last: int = -1
        export var engine: int = -1
        fn on_update(dt: float) {
            last = self.play_sound()
            if engine < 0 { engine = self.play_clip_looped("sfx/loop.wav", 0.5) }
        }
        "#,
    );
    let mut w = World::new();
    listener(&mut w);
    let id = scripted(&mut w);
    w.insert(
        id,
        AudioSource {
            path: "sfx/shot.wav".into(),
            spatial: false,
            ..AudioSource::default()
        },
    )
    .unwrap();
    let mut sim = sim_for(&project, &w, &AudioProjectSettings::default());
    sim.step_frames(120, DT);
    assert!(errors(&sim).is_empty(), "{:?}", errors(&sim));
    let a = &sim.state.audio;
    assert_eq!(
        a.clip_voice_count("sfx/shot.wav"),
        1,
        "restarted, not stacked"
    );
    let last = voice(&sim, id, "last");
    assert!(a.is_playing(last), "play_sound returns its voice");
    // The entity's own loop is controllable by id and follows the entity.
    let engine = voice(&sim, id, "engine");
    assert_eq!(a.voice_looping(engine), Some(true));
    assert_eq!(a.voice_volume(engine), Some(0.5));
    assert_eq!(a.voice_count(), 2);
}

#[test]
fn doppler_uses_physics_velocity_at_high_frame_rates() {
    // A velocity-driven body moved by 60 Hz physics, rendered at 144 Hz:
    // the doppler ratio must be steady, not saw-toothing between frames
    // that did and did not run a physics step.
    let project = Project::new(
        r#"
        fn on_start() { self.add_rigid_body("kinematic_velocity") }
        fn on_update(dt: float) { self.velocity = vec3(40, 0, 0) }
        "#,
    );
    let mut w = World::new();
    listener(&mut w);
    let car = scripted(&mut w);
    w.insert(
        car,
        Transform::from_translation(Vec3::new(-150.0, 0.0, -5.0)),
    )
    .unwrap();
    w.insert(
        car,
        AudioSource {
            path: "sfx/loop.wav".into(),
            looping: true,
            play_on_start: true,
            doppler: 1.0,
            max_distance: 300.0,
            ..AudioSource::default()
        },
    )
    .unwrap();
    let mut sim = sim_for(&project, &w, &AudioProjectSettings::default());
    let mut ratios = Vec::new();
    for _ in 0..288 {
        sim.step_frames(1, 1.0 / 144.0);
        let st = sim.audio_state();
        ratios.push(st.voices[0].doppler_ratio.unwrap());
    }
    assert!(errors(&sim).is_empty(), "{:?}", errors(&sim));
    // Approaching along x, 5 m off-axis: the line-of-sight speed changes
    // slowly; frame-to-frame jumps must be tiny.
    let worst = ratios
        .windows(2)
        .skip(20)
        .map(|w| (w[1] - w[0]).abs())
        .fold(0.0f32, f32::max);
    assert!(worst < 0.002, "doppler jitter {worst}");
    let last = *ratios.last().unwrap();
    assert!(last > 1.08 && last < 1.14, "approaching: {last}");
}

#[test]
fn host_pause_keeps_ui_audio_running() {
    let project = Project::new(
        r#"
        export var click: int = -1
        export var gameplay: int = -1
        fn on_start() {
            gameplay = audio.play_looped_on("sfx/loop.wav", "sfx", 1.0)
            click = audio.play_on("sfx/shot.wav", "ui")
        }
        "#,
    );
    let mut w = World::new();
    listener(&mut w);
    let id = scripted(&mut w);
    let mut sim = sim_for(&project, &w, &AudioProjectSettings::default());
    sim.step_frames(1, DT);
    let (click, gameplay) = (voice(&sim, id, "click"), voice(&sim, id, "gameplay"));
    sim.set_paused(true);
    let frozen = sim.state.audio.voice_playback_position(gameplay).unwrap();
    // The editor does not run frames while paused, only idle audio.
    for _ in 0..30 {
        sim.idle_audio(DT);
    }
    assert!(
        !sim.state.audio.is_playing(click),
        "the 0.3 s ui click finished"
    );
    assert_eq!(
        sim.state.audio.voice_playback_position(gameplay),
        Some(frozen)
    );
    assert_eq!(sim.state.time.frame, 1, "no gameplay frames ran");
}

#[test]
fn stream_failures_reach_the_engine_log() {
    let project = Project::new(
        r#"
        export var m: int = -1
        fn on_start() { m = audio.play_music("sfx/music.wav") }
        "#,
    );
    let mut w = World::new();
    listener(&mut w);
    let id = scripted(&mut w);
    let mut sim = sim_for(&project, &w, &AudioProjectSettings::default());
    // Load (and validate) the clip, then damage the file on disk.
    ember_runtime::bindings_audio::ensure_clip_mode(
        &mut sim.state,
        "sfx/music.wav",
        ember_runtime::audio::LoadMode::Stream,
    )
    .unwrap();
    let mut short = wav(30.0, 8000);
    short.truncate(44 + 3000);
    std::fs::write(project.root().join("sfx/music.wav"), short).unwrap();
    sim.step_frames(1, DT);
    let m = voice(&sim, id, "m");
    let start = std::time::Instant::now();
    while sim.state.audio.is_playing(m) && start.elapsed().as_secs() < 5 {
        sim.step_frames(1, DT);
        std::thread::yield_now();
    }
    assert!(!sim.state.audio.is_playing(m), "the failed music stopped");
    let logged: Vec<String> = sim
        .state
        .log
        .entries()
        .filter(|e| e.level == LogLevel::Error && e.source == "audio")
        .map(|e| e.message.clone())
        .collect();
    assert!(
        logged.iter().any(|e| e.contains("sfx/music.wav")),
        "{logged:?}"
    );
    // Deleting it: playing again is a script error, not a silent voice.
    std::fs::remove_file(project.root().join("sfx/music.wav")).unwrap();
    let r = sim.state.audio.play("sfx/music.wav", Default::default());
    assert!(r.is_err());
}

#[test]
fn instance_refusal_and_rolloff_factor_from_scripts() {
    let project = Project::new(
        r#"
        export var refused: int = -1
        export var factor_ok: bool = false
        fn on_start() {
            audio.limit_instances("sfx/shot.wav", 1, true)
            audio.play("sfx/shot.wav")
            refused = audio.play("sfx/shot.wav")
            let v = audio.play_at("sfx/loop.wav", vec3(0, 0, -5))
            audio.set_rolloff_factor(v, 2.0)
            factor_ok = true
        }
        "#,
    );
    let mut w = World::new();
    listener(&mut w);
    let id = scripted(&mut w);
    let mut sim = sim_for(&project, &w, &AudioProjectSettings::default());
    sim.step_frames(1, DT);
    assert!(errors(&sim).is_empty(), "{:?}", errors(&sim));
    assert_eq!(export(&sim, id, "refused"), Value::Int(0), "VoiceId::NONE");
    assert_eq!(export(&sim, id, "factor_ok"), Value::Bool(true));
    let st = sim.audio_state();
    let at = st.voices.iter().find(|v| v.clip == "sfx/loop.wav").unwrap();
    assert_eq!(at.attenuation.unwrap().factor, 2.0);
    assert_eq!(st.stats.refused, 1);
}
