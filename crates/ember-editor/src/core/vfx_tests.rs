//! Tests of the editor's particle preview, particle controls and LOD tools.

use ember_runtime::core::glam::Vec3;
use ember_runtime::core::{
    EmitterShape, EntityId, FloatRange, Lod, LodLevel, MeshRenderer, MeshSource, ParticleEmitter,
    Primitive, Transform,
};
use ember_runtime::particles::ParticleState;

use super::*;

fn project() -> (tempfile::TempDir, EditorCore) {
    let dir = tempfile::tempdir().unwrap();
    let mut core = EditorCore::open(dir.path(), true).unwrap();
    core.set_audio_enabled(false);
    (dir, core)
}

fn emitter(core: &mut EditorCore, play_on_start: bool) -> EntityId {
    let id = core.create_entity("Fire", None, None).unwrap();
    core.edit("Add emitter", |w, _| {
        w.insert(
            id,
            ParticleEmitter {
                play_on_start,
                rate: 60.0,
                lifetime: FloatRange::constant(5.0),
                shape: EmitterShape::Point,
                seed: 9,
                ..ParticleEmitter::default()
            },
        )
        .map_err(|e| invalid(e.to_string()))
    })
    .unwrap();
    id
}

fn count(core: &EditorCore, id: EntityId) -> usize {
    ember_runtime::particles::status(core.active_world(), id).1
}

#[test]
fn edit_mode_previews_emitters_without_touching_the_scene() {
    let (_dir, mut core) = project();
    // Emitters that wait for a script still play in the preview.
    let id = emitter(&mut core, false);
    let history = core.history.undo_len();
    core.dirty = false;
    for _ in 0..30 {
        core.tick(1.0 / 60.0);
    }
    assert!(
        (25..=35).contains(&count(&core, id)),
        "{}",
        count(&core, id)
    );
    // A hitch does not jump the effect ahead.
    core.tick(5.0);
    assert!(count(&core, id) < 45);
    // The preview is not an edit: no undo step, not dirty, not saved.
    assert_eq!(core.history.undo_len(), history);
    assert!(!core.dirty);
    core.save_scene(None).unwrap();
    let text = std::fs::read_to_string(core.project_dir.join(&core.scene_path)).unwrap();
    assert!(text.contains("particle_emitter"));
    assert!(!text.contains("ParticleState") && !text.contains("accumulator"));
    // Turning the preview off removes the previewed particles and stops ticking.
    core.set_particle_preview(false);
    assert_eq!(count(&core, id), 0);
    core.tick(1.0 / 60.0);
    assert!(!core.world.has::<ParticleState>(id));
    let info = core.particles_info();
    assert_eq!(info["preview"], false);
    assert_eq!(info["emitters"][0]["id"], id.0);
}

#[test]
fn a_step_holds_the_real_time_preview_until_reenabled() {
    let (_dir, mut core) = project();
    let id = emitter(&mut core, true);
    assert!(core.particle_preview_enabled());
    core.step_particle_preview(0.5).unwrap();
    assert_eq!(count(&core, id), 30);
    assert!(!core.particle_preview_enabled(), "held after a step");
    assert_eq!(core.particles_info()["preview"], false);
    // Editor frames do not add wall-clock time between steps.
    for _ in 0..10 {
        core.tick(1.0 / 60.0);
    }
    assert_eq!(count(&core, id), 30);
    core.step_particle_preview(0.5).unwrap();
    assert_eq!(count(&core, id), 60);
    // Turning it on resumes real time without removing particles.
    core.set_particle_preview(true);
    assert!(core.particle_preview_enabled());
    core.tick(0.1);
    assert!(count(&core, id) > 60);
}

#[test]
fn preview_steps_deterministically() {
    let (_dir, mut core) = project();
    let id = emitter(&mut core, true);
    core.set_particle_preview(false);
    assert_eq!(core.step_particle_preview(0.5).unwrap(), 30);
    assert_eq!(count(&core, id), 30);
    assert!(core.step_particle_preview(0.0).is_err());
    assert!(core.step_particle_preview(f64::NAN).is_err());
    assert!(core.step_particle_preview(MAX_PREVIEW_STEP + 1.0).is_err());
    let info = core.particles_info();
    assert_eq!(info["total_particles"], 30);
    assert_eq!(info["emitters"][0]["playing"], true);
    assert_eq!(info["emitters"][0]["max_particles"], 1000);
}

#[test]
fn controls_drive_the_preview_and_the_running_game() {
    let (_dir, mut core) = project();
    let id = emitter(&mut core, false);
    let out = core
        .particle_control(id, ParticleAction::Burst(12))
        .unwrap();
    assert_eq!(out["emitted"], 12);
    assert_eq!(out["particles"], 12);
    core.particle_control(id, ParticleAction::Stop).unwrap();
    core.step_particle_preview(0.5).unwrap();
    assert_eq!(
        count(&core, id),
        12,
        "a stopped emitter stays stopped in the preview"
    );
    assert_eq!(core.particles_info()["emitters"][0]["stopped"], true);
    core.particle_control(id, ParticleAction::Restart).unwrap();
    assert_eq!(count(&core, id), 0);
    core.step_particle_preview(0.25).unwrap();
    assert!(count(&core, id) > 10);
    core.particle_control(id, ParticleAction::Clear).unwrap();
    assert_eq!(count(&core, id), 0);
    // Bad input.
    assert!(
        core.particle_control(EntityId(99_999), ParticleAction::Play)
            .is_err()
    );
    let plain = core.create_entity("Plain", None, None).unwrap();
    assert!(core.particle_control(plain, ParticleAction::Play).is_err());
    assert!(ParticleAction::parse("explode", None).is_err());
    assert!(ParticleAction::parse("burst", Some(1_000_000)).is_err());
    assert_eq!(
        ParticleAction::parse("burst", None).unwrap(),
        ParticleAction::Burst(10)
    );

    // Play mode: the running game's emitter, which starts clean.
    core.start_play().unwrap();
    assert!(core.step_particle_preview(0.1).is_err());
    assert_eq!(count(&core, id), 0);
    core.particle_control(id, ParticleAction::Play).unwrap();
    core.step(30, 1.0 / 60.0).unwrap();
    assert!((25..=35).contains(&count(&core, id)));
    // Play-mode ticks do not run the edit preview.
    let edit_before = ember_runtime::particles::status(&core.world, id).1;
    core.tick(1.0 / 60.0);
    assert_eq!(
        ember_runtime::particles::status(&core.world, id).1,
        edit_before
    );
    core.stop_play();
}

fn lod_entity(core: &mut EditorCore) -> EntityId {
    let id = core
        .create_entity(
            "Rock",
            None,
            Some(Transform::from_translation(Vec3::new(0.0, 0.0, -20.0))),
        )
        .unwrap();
    core.edit("Add LOD", |w, _| {
        w.insert(
            id,
            MeshRenderer {
                mesh: MeshSource::Primitive(Primitive::Sphere),
                ..MeshRenderer::default()
            },
        )
        .map_err(|e| invalid(e.to_string()))?;
        w.insert(
            id,
            Lod {
                levels: vec![LodLevel {
                    mesh: MeshSource::Primitive(Primitive::Cube),
                    screen_size: 0.3,
                }],
                cull_distance: 100.0,
                ..Lod::default()
            },
        )
        .map_err(|e| invalid(e.to_string()))
    })
    .unwrap();
    id
}

#[test]
fn lod_info_and_preview() {
    let (_dir, mut core) = project();
    let id = lod_entity(&mut core);
    let info = core.lod_info(id).unwrap();
    assert_eq!(info["levels"].as_array().unwrap().len(), 2);
    assert_eq!(info["levels"][0]["mesh"]["Primitive"], "Sphere");
    assert_eq!(info["levels"][1]["mesh"]["Primitive"], "Cube");
    assert!((info["levels"][1]["screen_size"].as_f64().unwrap() - 0.3).abs() < 1e-6);
    assert_eq!(info["cull_distance"], 100.0);
    assert!(info["force_level"].is_null());
    assert!(info["camera_distance"].as_f64().unwrap() > 0.0);

    // The preview is a transient editor override: no edit, no undo step, not saved.
    let history = core.history.undo_len();
    core.dirty = false;
    core.set_lod_preview(id, Some(1)).unwrap();
    assert_eq!(core.lod_preview(id), Some(1));
    assert_eq!(core.lod_info(id).unwrap()["preview_level"], 1);
    assert_eq!(core.lod_previews().get(&id), Some(&1));
    assert_eq!(core.world.get::<Lod>(id).unwrap().force_level, None);
    assert_eq!(core.history.undo_len(), history);
    assert!(!core.dirty);
    assert!(
        core.set_lod_preview(id, Some(2)).is_err(),
        "only levels 0..=1 exist"
    );
    assert_eq!(
        core.lod_preview(id),
        Some(1),
        "a rejected level keeps the preview"
    );
    core.save_scene(None).unwrap();
    let text = std::fs::read_to_string(core.project_dir.join(&core.scene_path)).unwrap();
    assert!(!text.contains("force_level: Some"), "{text}");
    core.set_lod_preview(id, None).unwrap();
    assert_eq!(core.lod_preview(id), None);
    assert!(core.lod_info(id).unwrap()["preview_level"].is_null());
    // Opening another scene forgets previews.
    core.set_lod_preview(id, Some(0)).unwrap();
    let path = core.scene_path.clone();
    core.open_scene(&path).unwrap();
    assert!(core.lod_previews().is_empty());

    let plain = core.create_entity("Plain", None, None).unwrap();
    assert!(core.lod_info(plain).is_err());
    assert!(core.set_lod_preview(plain, Some(0)).is_err());
    assert!(core.lod_info(EntityId(99_999)).is_err());
}

#[test]
fn gpu_emitters_move_to_the_gpu_only_where_a_viewport_draws_them() {
    let (_dir, mut core) = project();
    let id = emitter(&mut core, true);
    core.edit("GPU", |w, _| {
        w.get_mut::<ParticleEmitter>(id).unwrap().gpu = true;
        Ok(())
    })
    .unwrap();
    // A headless editor simulates every emitter on the CPU.
    core.set_particle_preview(false);
    core.step_particle_preview(0.5).unwrap();
    let info = core.particles_info();
    assert_eq!(
        (info["gpu"].clone(), info["emitters"][0]["gpu"].clone()),
        (false.into(), false.into())
    );
    // The GUI allows it: the same count, now kept on the GPU, with the GPU's cap.
    core.set_gpu_particles(true);
    core.step_particle_preview(0.5).unwrap();
    let info = core.particles_info();
    assert_eq!(info["gpu"], true);
    assert_eq!(info["emitters"][0]["gpu"], true);
    assert_eq!(info["emitters"][0]["particles"], 60);
    assert_eq!(info["total_particles"], 60);
    // Play mode inherits the setting.
    core.start_play().unwrap();
    core.tick(1.0 / 60.0);
    let info = core.particles_info();
    assert_eq!(info["emitters"][0]["gpu"], true);
    core.set_gpu_particles(false);
    core.tick(1.0 / 60.0);
    assert_eq!(core.particles_info()["emitters"][0]["gpu"], false);
    core.stop_play();
}
