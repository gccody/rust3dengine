use super::*;
use ember_runtime::core::EffectPreset;

fn open() -> (tempfile::TempDir, EditorCore) {
    let dir = tempfile::tempdir().unwrap();
    let core = EditorCore::open(dir.path(), true).unwrap();
    (dir, core)
}

fn emitter(core: &EditorCore, id: EntityId) -> ParticleEmitter {
    (*core.world.get::<ParticleEmitter>(id).unwrap()).clone()
}

/// Sets `id`'s duration as an inspector edit would.
fn set_duration(core: &mut EditorCore, id: EntityId, d: f32) {
    core.edit("Inspector edit", |w, _| {
        w.get_mut::<ParticleEmitter>(id).unwrap().duration = d;
        Ok(())
    })
    .unwrap();
}

#[test]
fn saving_an_emitter_makes_an_asset_it_follows_and_undo_removes_the_file() {
    let (dir, mut core) = open();
    let fire = core
        .create_effect(EffectPreset::Fire, Vec3::ZERO, None)
        .unwrap();
    let path = core.save_effect_asset(fire, None).unwrap();
    assert_eq!(path, "effects/fire.vfx.ron");
    assert!(dir.path().join(&path).is_file());
    let e = emitter(&core, fire);
    assert_eq!(e.effect.as_deref(), Some(path.as_str()));
    assert!(e.overrides.is_empty());
    assert_eq!(core.effect_assets(), vec![path.clone()]);
    let asset = core.effect_asset(&path).unwrap();
    assert_eq!(asset.duration, EffectPreset::Fire.emitter().duration);
    // A second save picks a free name; an explicit taken name is refused.
    assert_eq!(core.free_effect_path("Fire"), "effects/fire_2.vfx.ron");
    assert!(core.save_effect_asset(fire, Some(&path)).is_err());
    assert!(
        core.save_effect_asset(fire, Some("effects/fire.ron"))
            .is_err()
    );
    // One undo step removes the file and the link.
    core.undo().unwrap();
    assert!(!dir.path().join(&path).exists());
    assert_eq!(emitter(&core, fire).effect, None);
    core.redo().unwrap();
    assert!(dir.path().join(&path).is_file());
    assert_eq!(emitter(&core, fire).effect.as_deref(), Some(path.as_str()));
}

#[test]
fn edits_become_overrides_apply_updates_every_instance_and_revert_restores() {
    let (_dir, mut core) = open();
    let a = core
        .create_effect(EffectPreset::Fire, Vec3::ZERO, None)
        .unwrap();
    let path = core.save_effect_asset(a, None).unwrap();
    let b = core
        .create_effect_from_asset(&path, Vec3::new(3.0, 0.0, 0.0), None)
        .unwrap();
    let c = core
        .create_effect_from_asset(&path, Vec3::new(6.0, 0.0, 0.0), None)
        .unwrap();
    assert_eq!(core.world.name(b), "Fire");
    assert_eq!(core.effect_instances(&path), vec![a, b, c]);

    // c keeps a different seed of its own.
    core.edit("Inspector edit", |w, _| {
        w.get_mut::<ParticleEmitter>(c).unwrap().seed = 42;
        Ok(())
    })
    .unwrap();
    assert_eq!(emitter(&core, c).overrides, vec!["seed".to_string()]);

    // a gets a longer duration and applies it: b and c follow, c keeps its seed.
    set_duration(&mut core, a, 9.0);
    assert_eq!(emitter(&core, a).overrides, vec!["duration".to_string()]);
    let others = core.apply_effect(a).unwrap();
    assert_eq!(others, vec![b, c]);
    assert!(emitter(&core, a).overrides.is_empty());
    assert_eq!(emitter(&core, b).duration, 9.0);
    assert_eq!(emitter(&core, c).duration, 9.0);
    assert_eq!(emitter(&core, c).seed, 42);
    assert_eq!(core.effect_asset(&path).unwrap().duration, 9.0);

    // Undo puts the asset file and every instance back in one step.
    core.undo().unwrap();
    assert_eq!(
        emitter(&core, b).duration,
        EffectPreset::Fire.emitter().duration
    );
    assert_eq!(
        core.effect_asset(&path).unwrap().duration,
        EffectPreset::Fire.emitter().duration
    );
    core.redo().unwrap();
    assert_eq!(emitter(&core, b).duration, 9.0);

    // Setting a value back to the asset's removes the override.
    core.edit("Inspector edit", |w, _| {
        w.get_mut::<ParticleEmitter>(c).unwrap().seed = 0;
        Ok(())
    })
    .unwrap();
    assert!(emitter(&core, c).overrides.is_empty());

    // Revert one field, then all.
    set_duration(&mut core, b, 2.0);
    core.edit("Inspector edit", |w, _| {
        w.get_mut::<ParticleEmitter>(b).unwrap().seed = 5;
        Ok(())
    })
    .unwrap();
    assert_eq!(
        emitter(&core, b).overrides,
        vec!["duration".to_string(), "seed".to_string()]
    );
    assert!(core.revert_effect(b, Some("looping")).is_err());
    core.revert_effect(b, Some("duration")).unwrap();
    assert_eq!(emitter(&core, b).duration, 9.0);
    assert_eq!(emitter(&core, b).overrides, vec!["seed".to_string()]);
    core.revert_effect(b, None).unwrap();
    assert_eq!(emitter(&core, b).seed, 0);
    assert!(emitter(&core, b).overrides.is_empty());

    // Unlinking keeps the values and stops following.
    core.unlink_effect(b).unwrap();
    assert_eq!(emitter(&core, b).effect, None);
    assert_eq!(emitter(&core, b).duration, 9.0);
    assert!(core.unlink_effect(b).is_err());
    assert!(core.apply_effect(b).is_err());
    assert_eq!(core.effect_instances(&path), vec![a, c]);
}

#[test]
fn an_asset_changed_on_disk_updates_its_emitters_as_one_undo_step() {
    let (dir, mut core) = open();
    let a = core
        .create_effect(EffectPreset::Smoke, Vec3::ZERO, None)
        .unwrap();
    let path = core.save_effect_asset(a, Some("fx/smoke.vfx.ron")).unwrap();
    core.edit("Inspector edit", |w, _| {
        w.get_mut::<ParticleEmitter>(a).unwrap().seed = 3;
        Ok(())
    })
    .unwrap();
    // Another program changes the asset.
    let mut other = EffectPreset::Smoke.emitter();
    other.duration = 7.5;
    other.seed = 11;
    let text = EffectAsset::from_emitter(&other).to_ron().unwrap();
    std::fs::write(dir.path().join(&path), text).unwrap();
    let changed = core.poll_asset_changes();
    assert_eq!(changed, vec![path.clone()]);
    assert_eq!(emitter(&core, a).duration, 7.5);
    assert_eq!(emitter(&core, a).seed, 3, "the override is kept");
    assert!(core.poll_asset_changes().is_empty());
    core.undo().unwrap();
    assert_eq!(
        emitter(&core, a).duration,
        EffectPreset::Smoke.emitter().duration
    );

    // A broken asset leaves the emitters alone.
    std::fs::write(dir.path().join(&path), "(not ron").unwrap();
    core.poll_asset_changes();
    assert_eq!(
        emitter(&core, a).duration,
        EffectPreset::Smoke.emitter().duration
    );
    assert!(core.link_effect(a, &path).is_err());
}

#[test]
fn opening_a_scene_brings_emitters_up_to_date_and_old_scenes_load() {
    let (dir, mut core) = open();
    let a = core
        .create_effect(EffectPreset::Dust, Vec3::ZERO, None)
        .unwrap();
    let plain = core
        .create_effect(EffectPreset::Fire, Vec3::ZERO, None)
        .unwrap();
    let path = core.save_effect_asset(a, None).unwrap();
    let scene = core.save_scene(None).unwrap();
    // The saved scene names the asset only on the linked emitter.
    let text = std::fs::read_to_string(dir.path().join(&scene)).unwrap();
    assert_eq!(text.matches("effect: \"effects/").count(), 1, "{text}");
    // The asset changes while the scene is closed.
    let mut changed = EffectPreset::Dust.emitter();
    changed.max_particles = 77;
    std::fs::write(
        dir.path().join(&path),
        EffectAsset::from_emitter(&changed).to_ron().unwrap(),
    )
    .unwrap();
    core.open_scene(&scene).unwrap();
    assert_eq!(emitter(&core, a).max_particles, 77);
    assert_eq!(emitter(&core, plain), EffectPreset::Fire.emitter());
    assert!(core.dirty, "the updated values still need saving");
}

#[test]
fn linking_takes_the_asset_and_adds_an_emitter_when_missing() {
    let (_dir, mut core) = open();
    let a = core
        .create_effect(EffectPreset::MagicSwirl, Vec3::ZERO, None)
        .unwrap();
    let path = core.save_effect_asset(a, None).unwrap();
    let empty = core.world.spawn_named("Torch");
    core.link_effect(empty, &path).unwrap();
    let e = emitter(&core, empty);
    assert_eq!(e.effect.as_deref(), Some(path.as_str()));
    assert_eq!(
        e.max_particles,
        EffectPreset::MagicSwirl.emitter().max_particles
    );
    assert!(core.link_effect(empty, "effects/missing.vfx.ron").is_err());
    assert!(core.link_effect(EntityId(9999), &path).is_err());
    assert!(
        core.create_effect_from_asset(&path, Vec3::NAN, None)
            .is_err()
    );
    assert_eq!(display_name("camp_fire-big"), "Camp Fire Big");
    assert_eq!(file_stem("  Big Fire!! "), "big_fire");
    assert_eq!(file_stem("!!"), "effect");
}
