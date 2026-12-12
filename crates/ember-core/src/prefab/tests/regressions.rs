//! Regression tests for problems found while battle-testing linked prefabs:
//! entity references inside overrides, load scaling, reparented members,
//! missing or half-written prefab files, script field merging, expansion
//! limits, stale-override warnings and the instance root's placement.

use std::time::Instant;

use super::*;
use crate::physics::Joint;

/// Root "Rig" with children "A" (key 2) and "B" (key 3, a point light).
fn write_rig(assets: &MemAssets, cache: &mut PrefabCache) -> String {
    let mut w = World::new();
    let root = w.spawn_named("Rig");
    let a = w.spawn_named("A");
    let b = w.spawn_named("B");
    w.insert(b, PointLight::default()).unwrap();
    w.set_parent(a, Some(root)).unwrap();
    w.set_parent(b, Some(root)).unwrap();
    let created = cache
        .create_prefab(&mut w, root, "prefabs/rig.prefab.ron")
        .unwrap();
    assets.write(&created.path, &created.text);
    created.path
}

/// Saves `w` as a scene document (placeholders for missing prefabs), loads
/// it back and expands its instances.
fn save_load(w: &World, cache: &mut PrefabCache) -> (World, String) {
    let (records, _) = cache.document_records(w, None);
    let text = SceneFile::from_records("T", Default::default(), records)
        .to_ron()
        .unwrap();
    let mut back = SceneFile::from_ron(&text).unwrap().to_world().unwrap();
    cache.materialize_instances(&mut back);
    (back, text)
}

fn entity_field(w: &World, id: EntityId, name: &str) -> EntityId {
    match w.get::<Script>(id).unwrap().fields.get(name) {
        Some(FieldValue::Entity(e)) => *e,
        other => panic!("field {name}: {other:?}"),
    }
}

// ---------------------------------------------------------------- references

#[test]
fn override_references_follow_a_duplicated_instance() {
    let (assets, mut cache) = setup();
    let mut pw = World::new();
    let root = pw.spawn_named("Turret");
    let barrel = pw.spawn_named("Barrel");
    let muzzle = pw.spawn_named("Muzzle");
    pw.set_parent(barrel, Some(root)).unwrap();
    pw.set_parent(muzzle, Some(root)).unwrap();
    let mut s = Script::new("t.spk");
    s.fields.insert("aim".into(), FieldValue::Entity(barrel));
    pw.insert(root, s).unwrap();
    pw.insert(
        root,
        Joint {
            target: barrel,
            ..Joint::default()
        },
    )
    .unwrap();
    let created = cache
        .create_prefab(&mut pw, root, "p/turret.prefab.ron")
        .unwrap();
    assets.write(&created.path, &created.text);
    let mut w = World::new();
    let r = cache
        .instantiate(&mut w, "p/turret.prefab.ron", None, None, true)
        .unwrap();
    // The instance aims its script field and joint at its muzzle instead.
    let m = member(&w, r, "3");
    w.get_mut::<Script>(r)
        .unwrap()
        .fields
        .insert("aim".into(), FieldValue::Entity(m));
    w.get_mut::<Joint>(r).unwrap().target = m;
    cache.sync_all(&mut w);
    assert!(inst_of(&w, r).overrides["1"].set.contains_key("joint"));
    // The copy is rebuilt straight away, without a sync in between.
    let copy = w.duplicate(r).unwrap();
    cache.rebuild_instance(&mut w, copy).unwrap();
    let copy_muzzle = member(&w, copy, "3");
    assert_ne!(copy_muzzle, m);
    assert_eq!(entity_field(&w, copy, "aim"), copy_muzzle);
    assert_eq!(w.get::<Joint>(copy).unwrap().target, copy_muzzle);
    // The original is untouched.
    assert_eq!(entity_field(&w, r, "aim"), m);
}

#[test]
fn remapping_a_record_remaps_override_values() {
    let mut inst = PrefabInstance {
        path: "p.prefab.ron".into(),
        entities: BTreeMap::from([("1".into(), EntityId(5)), ("2".into(), EntityId(6))]),
        ..PrefabInstance::default()
    };
    let fields = |pairs: &[(&str, Value)]| -> BTreeMap<String, Value> {
        pairs
            .iter()
            .map(|(k, v)| (k.to_string(), v.clone()))
            .collect()
    };
    inst.overrides.insert(
        "1".into(),
        EntityOverride {
            set: BTreeMap::from([
                (
                    "script".into(),
                    fields(&[
                        ("fields/a/Entity", serde_json::json!(6)),
                        ("fields/b", serde_json::json!({"Entity": 6})),
                        ("fields/c", serde_json::json!({"Int": 6})),
                        ("fields/Entity", serde_json::json!({"Float": 6.0})),
                    ]),
                ),
                ("joint".into(), fields(&[("target", serde_json::json!(6))])),
                (
                    "two_bone_ik".into(),
                    fields(&[
                        ("target", serde_json::json!(5)),
                        ("pole", serde_json::json!(6)),
                        ("weight", serde_json::json!(6.0)),
                    ]),
                ),
                (
                    "look_at_ik".into(),
                    fields(&[("target", serde_json::json!(6))]),
                ),
                (
                    "foot_ik".into(),
                    fields(&[("pelvis", serde_json::json!(5))]),
                ),
                (
                    "particle_emitter".into(),
                    fields(&[(
                        "sub_emitters",
                        serde_json::json!([{"emitter": 5, "count": 6}, {"emitter": 99}]),
                    )]),
                ),
                (
                    "skin".into(),
                    fields(&[("joints", serde_json::json!([5, 6, 0, 99]))]),
                ),
                (
                    "transform".into(),
                    fields(&[("translation", serde_json::json!([6.0, 6.0, 6.0]))]),
                ),
            ]),
            removed: BTreeSet::new(),
        },
    );
    let mut rec = EntityRecord {
        id: EntityId(5),
        prefab_instance: Some(inst),
        ..EntityRecord::default()
    };
    rec.remap_entity_refs(&mut |e| match e.0 {
        5 => Some(EntityId(50)),
        6 => Some(EntityId(60)),
        _ => None,
    });
    let inst = rec.prefab_instance.unwrap();
    assert_eq!(inst.entities["2"], EntityId(60));
    let set = &inst.overrides["1"].set;
    assert_eq!(set["script"]["fields/a/Entity"], serde_json::json!(60));
    assert_eq!(set["script"]["fields/b"], serde_json::json!({"Entity": 60}));
    // Not entity values: untouched.
    assert_eq!(set["script"]["fields/c"], serde_json::json!({"Int": 6}));
    assert_eq!(
        set["script"]["fields/Entity"],
        serde_json::json!({"Float": 6.0})
    );
    assert_eq!(
        set["transform"]["translation"],
        serde_json::json!([6.0, 6.0, 6.0])
    );
    assert_eq!(set["joint"]["target"], serde_json::json!(60));
    assert_eq!(set["two_bone_ik"]["target"], serde_json::json!(50));
    assert_eq!(set["two_bone_ik"]["pole"], serde_json::json!(60));
    assert_eq!(set["two_bone_ik"]["weight"], serde_json::json!(6.0));
    assert_eq!(set["look_at_ik"]["target"], serde_json::json!(60));
    assert_eq!(set["foot_ik"]["pelvis"], serde_json::json!(50));
    assert_eq!(
        set["particle_emitter"]["sub_emitters"],
        serde_json::json!([{"emitter": 50, "count": 6}, {"emitter": 0}]),
        "sub-emitter targets are references, counts are not"
    );
    // Dropped references become invalid; invalid ones stay invalid.
    assert_eq!(set["skin"]["joints"], serde_json::json!([50, 60, 0, 0]));
}

// ------------------------------------------------------------------- scaling

#[test]
fn loading_is_linear_in_the_number_of_instances() {
    let (assets, mut cache) = setup();
    let rig = write_rig(&assets, &mut cache);
    let n = 8000u64;
    let mut roots = String::new();
    for i in 1..=n {
        roots.push_str(&format!("(id: {i}, prefab_instance: (path: \"{rig}\")),"));
    }
    let scene = format!("(version: 2, entities: [{roots}])");
    let mut w = SceneFile::from_ron(&scene).unwrap().to_world().unwrap();
    let t = Instant::now();
    let errors = cache.materialize_instances(&mut w);
    let materialize = t.elapsed();
    assert!(errors.is_empty(), "{errors:?}");
    assert_eq!(w.len() as u64, 3 * n);
    let t = Instant::now();
    assert!(cache.sync_all(&mut w).is_empty());
    let sync = t.elapsed();
    // Quadratic behaviour took about 14 s here (optimized); linear takes a
    // small fraction of a second. The bound is generous for slow, busy
    // machines while still catching a regression.
    assert!(
        materialize.as_secs_f64() < 5.0 && sync.as_secs_f64() < 5.0,
        "materialize {materialize:?}, sync {sync:?}"
    );
    // Rebuilding every instance after a prefab change is linear too.
    let t = Instant::now();
    cache.invalidate(&rig);
    assert_eq!(
        cache.rebuild_dependents(&mut w, &rig).unwrap().len() as u64,
        n
    );
    assert!(t.elapsed().as_secs_f64() < 5.0, "rebuild {:?}", t.elapsed());
}

#[test]
fn total_expansion_of_a_document_is_bounded() {
    let (assets, mut cache) = setup();
    let mut ents = String::from("(id: 1)");
    for i in 2..=100u64 {
        ents.push_str(&format!(", (id: {i}, parent: 1)"));
    }
    assets.write(
        "p/big.prefab.ron",
        &format!("(version: 2, root: 1, entities: [{ents}])"),
    );
    let mut roots = String::new();
    for i in 1..=30u64 {
        roots.push_str(&format!(
            "(id: {i}, prefab_instance: (path: \"p/big.prefab.ron\")),"
        ));
    }
    let scene = format!("(version: 2, entities: [{roots}])");
    let mut w = SceneFile::from_ron(&scene).unwrap().to_world().unwrap();
    cache.set_document_expansion_limit(1000);
    let errors = cache.materialize_instances(&mut w);
    // 10 instances fit the budget; the other 20 stay unexpanded roots.
    assert_eq!(errors.len(), 20);
    assert!(errors[0].1.to_string().contains("1000"), "{}", errors[0].1);
    assert_eq!(w.len(), 10 * 100 + 20);
}

#[test]
fn oversized_scene_documents_are_rejected() {
    let text = " ".repeat(crate::scene::MAX_SCENE_BYTES + 1);
    assert!(matches!(
        SceneFile::from_ron(&text),
        Err(SceneError::TooLarge(_))
    ));
}

// ----------------------------------------------------------------- structure

#[test]
fn reparenting_a_member_inside_the_instance_detaches_it_and_survives_reload() {
    let (assets, mut cache) = setup();
    let rig = write_rig(&assets, &mut cache);
    let mut w = World::new();
    let r = cache.instantiate(&mut w, &rig, None, None, true).unwrap();
    let a = member(&w, r, "2");
    let b = member(&w, r, "3");
    w.get_mut::<PointLight>(b).unwrap().intensity = 7.0;
    w.set_parent(b, Some(a)).unwrap();
    assert!(cache.sync_instance(&mut w, r).unwrap());
    let inst = inst_of(&w, r);
    assert!(inst.removed.contains("3") && !inst.entities.contains_key("3"));
    assert!(
        cache
            .take_warnings()
            .iter()
            .any(|m| m.contains("no longer linked")),
        "detaching is reported"
    );
    let (back, _) = save_load(&w, &mut cache);
    assert_eq!(back.parent(b), Some(a));
    assert_eq!(back.get::<PointLight>(b).unwrap().intensity, 7.0);
    // No second copy of B was created.
    assert_eq!(back.len(), w.len());
}

#[test]
fn moving_a_member_out_of_the_instance_keeps_it_where_it_was_moved() {
    let (assets, mut cache) = setup();
    let rig = write_rig(&assets, &mut cache);
    let mut w = World::new();
    let shelf = w.spawn_named("Shelf");
    let r = cache.instantiate(&mut w, &rig, None, None, true).unwrap();
    let b = member(&w, r, "3");
    let sticker = w.spawn_named("Sticker");
    w.set_parent(sticker, Some(b)).unwrap();
    w.get_mut::<PointLight>(b).unwrap().intensity = 42.0;
    w.set_parent(b, Some(shelf)).unwrap();
    cache.sync_all(&mut w);
    // Not a bogus transform override: the move is a removal.
    let inst = inst_of(&w, r);
    assert!(inst.removed.contains("3"));
    assert!(!inst.overrides.contains_key("3"));
    let (back, text) = save_load(&w, &mut cache);
    assert_eq!(back.parent(b), Some(shelf), "{text}");
    assert_eq!(back.get::<PointLight>(b).unwrap().intensity, 42.0);
    assert_eq!(back.parent(sticker), Some(b));
    assert_eq!(
        back.children(r).len(),
        1,
        "B is not recreated in the instance"
    );
}

#[test]
fn moving_a_nested_member_detaches_its_prefab_children_too() {
    let (assets, mut cache) = setup();
    let lamp = write_lamp(&assets, &mut cache);
    let street = write_street(&assets, &mut cache, &lamp);
    let mut w = World::new();
    let shelf = w.spawn_named("Shelf");
    let s = cache
        .instantiate(&mut w, &street, None, None, true)
        .unwrap();
    let lamp_a = member(&w, s, "2");
    let bulb_a = member(&w, s, "2/2");
    w.set_parent(lamp_a, Some(shelf)).unwrap();
    cache.sync_all(&mut w);
    let inst = inst_of(&w, s);
    assert!(inst.removed.contains("2") && inst.removed.contains("2/2"));
    let (back, _) = save_load(&w, &mut cache);
    assert_eq!(back.parent(lamp_a), Some(shelf));
    assert_eq!(back.parent(bulb_a), Some(lamp_a));
    assert_eq!(back.len(), w.len());
}

// ---------------------------------------------------------- missing prefabs

#[test]
fn edits_while_the_prefab_is_missing_are_saved_as_a_placeholder() {
    let (assets, mut cache) = setup();
    let lamp = write_lamp(&assets, &mut cache);
    let text = String::from_utf8(assets.read(&lamp).unwrap()).unwrap();
    let mut w = World::new();
    let a = cache
        .instantiate(
            &mut w,
            &lamp,
            None,
            Some(Transform::from_translation(Vec3::X)),
            true,
        )
        .unwrap();
    let bulb = member(&w, a, "2");
    let added = w.spawn_named("Added");
    w.set_parent(added, Some(bulb)).unwrap();
    // The prefab disappears (a teammate's checkout); the user keeps editing.
    assets.remove(&lamp);
    assert_eq!(cache.changed_paths(), vec![lamp.clone()]);
    cache.invalidate(&lamp);
    assert!(cache.rebuild_dependents(&mut w, &lamp).unwrap().is_empty());
    w.get_mut::<PointLight>(bulb).unwrap().intensity = 99.0;
    // Overrides are still recorded, against the last good expansion.
    assert!(cache.sync_instance(&mut w, a).unwrap());
    assert_eq!(
        inst_of(&w, a).overrides["2"].set["point_light"]["intensity"],
        serde_json::json!(99.0)
    );
    let (records, warnings) = cache.document_records(&w, None);
    assert_eq!(warnings.len(), 1, "{warnings:?}");
    assert!(records.iter().any(|r| r.id == bulb), "members are stored");
    let saved = SceneFile::from_records("T", Default::default(), records)
        .to_ron()
        .unwrap();
    assert!(saved.contains("99"), "{saved}");
    // Reopened while the prefab is still missing: nothing is lost.
    let mut back = SceneFile::from_ron(&saved).unwrap().to_world().unwrap();
    assert_eq!(cache.materialize_instances(&mut back).len(), 1);
    assert_eq!(back.get::<PointLight>(bulb).unwrap().intensity, 99.0);
    assert_eq!(back.parent(added), Some(bulb));
    assert_eq!(back.get::<Transform>(a).unwrap().translation, Vec3::X);
    // The prefab comes back: the placeholder relinks with its overrides.
    assets.write(&lamp, &text);
    assert_eq!(cache.changed_paths(), vec![lamp.clone()]);
    cache.invalidate(&lamp);
    assert_eq!(cache.rebuild_dependents(&mut back, &lamp).unwrap(), vec![a]);
    assert_eq!(member(&back, a, "2"), bulb);
    assert_eq!(back.get::<PointLight>(bulb).unwrap().intensity, 99.0);
    assert_eq!(back.parent(added), Some(bulb));
    assert_eq!(back.len(), 3);
    let (records, warnings) = cache.document_records(&back, None);
    assert!(warnings.is_empty());
    assert!(!records.iter().any(|r| r.id == bulb), "compact again");
}

#[test]
fn a_half_written_prefab_never_becomes_overrides() {
    let (assets, mut cache) = setup();
    let lamp = write_lamp(&assets, &mut cache);
    let original = String::from_utf8(assets.read(&lamp).unwrap()).unwrap();
    let mut w = World::new();
    let a = cache.instantiate(&mut w, &lamp, None, None, true).unwrap();
    let bulb = member(&w, a, "2");
    // The way the editor polls: sync, invalidate, rebuild.
    let poll = |cache: &mut PrefabCache, w: &mut World| {
        let changed = cache.changed_paths();
        cache.sync_all(w);
        for p in &changed {
            cache.invalidate(p);
            let _ = cache.rebuild_dependents(w, p);
        }
        cache.sync_all(w);
    };
    assets.write(&lamp, &original[..original.len() / 2]);
    poll(&mut cache, &mut w);
    assert_eq!(w.children(a), vec![bulb], "the broken file changes nothing");
    assert!(inst_of(&w, a).overrides.is_empty());
    // An edit while the file is broken syncs against the last good version.
    w.get_mut::<PointLight>(bulb).unwrap().range = 4.0;
    cache.sync_all(&mut w);
    assert_eq!(inst_of(&w, a).overrides.len(), 1);
    assets.write(&lamp, &original.replace("\"Bulb\"", "\"Light\""));
    poll(&mut cache, &mut w);
    assert_eq!(w.name(bulb), "Light", "the prefab change propagates");
    let inst = inst_of(&w, a);
    assert_eq!(inst.overrides.len(), 1, "{:?}", inst.overrides);
    assert!(!inst.overrides["2"].set.contains_key("name"));
    assert_eq!(w.get::<PointLight>(bulb).unwrap().range, 4.0);
}

#[test]
fn relinking_points_an_instance_at_a_moved_prefab() {
    let (assets, mut cache) = setup();
    let lamp = write_lamp(&assets, &mut cache);
    let text = String::from_utf8(assets.read(&lamp).unwrap()).unwrap();
    let mut w = World::new();
    let a = cache.instantiate(&mut w, &lamp, None, None, true).unwrap();
    let bulb = member(&w, a, "2");
    w.get_mut::<PointLight>(bulb).unwrap().intensity = 3.0;
    cache.sync_all(&mut w);
    // Renamed outside the editor.
    assets.remove(&lamp);
    assets.write("prefabs/lantern.prefab.ron", &text);
    cache.clear();
    assert!(
        cache
            .relink(&mut w, a, "prefabs/missing.prefab.ron")
            .is_err()
    );
    assert_eq!(inst_of(&w, a).path, lamp, "a failed relink changes nothing");
    cache
        .relink(&mut w, a, "prefabs/lantern.prefab.ron")
        .unwrap();
    let inst = inst_of(&w, a);
    assert_eq!(inst.path, "prefabs/lantern.prefab.ron");
    assert_eq!(inst.entities["2"], bulb);
    assert_eq!(w.get::<PointLight>(bulb).unwrap().intensity, 3.0);
    assert!(cache.document_records(&w, None).1.is_empty());
}

// ------------------------------------------------------------ field merging

#[test]
fn adding_a_script_field_does_not_mask_later_prefab_changes() {
    let (assets, mut cache) = setup();
    let mut pw = World::new();
    let root = pw.spawn_named("Enemy");
    let mut s = Script::new("enemy.spk");
    s.fields.insert("speed".into(), FieldValue::Float(1.0));
    s.fields.insert("armor".into(), FieldValue::Int(1));
    pw.insert(root, s).unwrap();
    let created = cache
        .create_prefab(&mut pw, root, "p/enemy.prefab.ron")
        .unwrap();
    assets.write(&created.path, &created.text);
    let mut w = World::new();
    let r = cache
        .instantiate(&mut w, "p/enemy.prefab.ron", None, None, true)
        .unwrap();
    {
        let mut script = w.get_mut::<Script>(r).unwrap();
        script.fields.insert("health".into(), FieldValue::Int(5));
        script.fields.insert("armor".into(), FieldValue::Int(3));
    }
    cache.sync_all(&mut w);
    let ov = &inst_of(&w, r).overrides["1"].set["script"];
    assert_eq!(
        ov.keys().collect::<Vec<_>>(),
        vec!["fields/armor/Int", "fields/health"]
    );
    let text = String::from_utf8(assets.read("p/enemy.prefab.ron").unwrap()).unwrap();
    let new = text.replace("Float(1.0)", "Float(2.0)");
    assert_ne!(new, text);
    assets.write("p/enemy.prefab.ron", &new);
    cache.invalidate("p/enemy.prefab.ron");
    cache
        .rebuild_dependents(&mut w, "p/enemy.prefab.ron")
        .unwrap();
    let fields = w.get::<Script>(r).unwrap().fields.clone();
    assert_eq!(
        fields["speed"],
        FieldValue::Float(2.0),
        "prefab change applies"
    );
    assert_eq!(fields["health"], FieldValue::Int(5), "added field kept");
    assert_eq!(fields["armor"], FieldValue::Int(3), "override kept");
    // A field the instance removed is stored as the whole map.
    w.get_mut::<Script>(r).unwrap().fields.remove("speed");
    cache.sync_all(&mut w);
    let ov = &inst_of(&w, r).overrides["1"].set["script"];
    assert_eq!(ov.keys().collect::<Vec<_>>(), vec!["fields"]);
    let before = w.record(r).unwrap();
    cache.rebuild_instance(&mut w, r).unwrap();
    assert_eq!(w.record(r).unwrap(), before);
}

#[test]
fn arrays_of_objects_are_compared_per_element_and_vectors_whole() {
    let base = serde_json::json!({
        "items": [{"a": 1, "b": 1}, {"a": 2, "b": 2}],
        "v": [1.0, 2.0, 3.0],
        "tags": ["x"],
    });
    let target = serde_json::json!({
        "items": [{"a": 1, "b": 1}, {"a": 2, "b": 5}],
        "v": [1.0, 2.0, 4.0],
        "tags": ["x", "y"],
    });
    let mut out = BTreeMap::new();
    diff_json(
        ComponentKind::Collider,
        &base,
        &target,
        String::new(),
        &mut out,
    );
    assert_eq!(
        out.keys().collect::<Vec<_>>(),
        vec!["items/1/b", "tags", "v"]
    );
    assert_eq!(out["v"], serde_json::json!([1.0, 2.0, 4.0]));
    // The patch applies exactly, array indices included.
    let mut patched = base.clone();
    for (path, v) in &out {
        assert!(set_at_path(&mut patched, path, v.clone(), false), "{path}");
    }
    assert_eq!(patched, target);
    assert!(!set_at_path(
        &mut patched,
        "items/7/b",
        serde_json::json!(0),
        false
    ));
}

// ------------------------------------------------------------------ warnings

#[test]
fn overrides_of_deleted_prefab_entities_and_stale_fields_are_reported() {
    let (assets, mut cache) = setup();
    let rig = write_rig(&assets, &mut cache);
    let mut w = World::new();
    let r = cache.instantiate(&mut w, &rig, None, None, true).unwrap();
    let b = member(&w, r, "3");
    w.get_mut::<PointLight>(b).unwrap().intensity = 42.0;
    cache.sync_all(&mut w);
    let mut doc =
        Prefab::from_ron(&String::from_utf8(assets.read(&rig).unwrap()).unwrap()).unwrap();
    doc.entities.retain(|e| e.id != EntityId(3));
    assets.write(&rig, &doc.to_ron().unwrap());
    cache.invalidate(&rig);
    cache.rebuild_dependents(&mut w, &rig).unwrap();
    let warnings = cache.take_warnings();
    assert!(
        warnings
            .iter()
            .any(|m| m.contains("prefab entity 3") && m.contains("dropped")),
        "{warnings:?}"
    );
    // Stale overrides found while loading a document reach the warnings.
    let scene = format!(
        r#"(version: 2, entities: [(id: 1, prefab_instance: (path: "{rig}", overrides: {{"1": (set: {{"name": {{"nope": 1}}}})}}))])"#
    );
    let mut loaded = SceneFile::from_ron(&scene).unwrap().to_world().unwrap();
    assert!(cache.materialize_instances(&mut loaded).is_empty());
    let warnings = cache.take_warnings();
    assert!(
        warnings
            .iter()
            .any(|m| m.starts_with("prefab instance #1:") && m.contains("name.nope")),
        "{warnings:?}"
    );
}

// ----------------------------------------------------------------- placement

/// A prefab whose root has no transform, with one child.
fn write_marker(assets: &MemAssets) -> String {
    let path = "prefabs/marker.prefab.ron";
    assets.write(
        path,
        r#"(version: 2, root: 1, entities: [(id: 1, name: "Marker"), (id: 2, name: "Flag", parent: 1, transform: (translation: (0.0, 1.0, 0.0)))])"#,
    );
    path.to_string()
}

#[test]
fn placing_a_root_without_a_transform_records_no_override() {
    let (assets, mut cache) = setup();
    let marker = write_marker(&assets);
    let mut w = World::new();
    let a = cache
        .instantiate(
            &mut w,
            &marker,
            None,
            Some(Transform::from_translation(Vec3::new(3.0, 0.0, 1.0))),
            true,
        )
        .unwrap();
    cache.sync_all(&mut w);
    assert!(inst_of(&w, a).overrides.is_empty(), "{:?}", inst_of(&w, a));
    assert!(cache.list_overrides(&mut w, a).unwrap().is_empty());
}

#[test]
fn root_translation_and_rotation_are_placement_and_scale_is_an_override() {
    let (assets, mut cache) = setup();
    let lamp = write_lamp(&assets, &mut cache);
    let mut w = World::new();
    let a = cache.instantiate(&mut w, &lamp, None, None, true).unwrap();
    let placed = Transform {
        translation: Vec3::new(5.0, 0.0, -2.0),
        rotation: glam::Quat::from_rotation_y(1.0),
        scale: Vec3::ONE,
    };
    w.insert(a, placed).unwrap();
    cache.sync_all(&mut w);
    assert!(inst_of(&w, a).overrides.is_empty());
    // Placement survives rebuilds from a changed prefab.
    edit_prefab(&assets, &mut cache, &lamp, |pw, root| {
        pw.insert(root, Transform::from_translation(Vec3::splat(9.0)))
            .unwrap();
    });
    cache.invalidate(&lamp);
    cache.rebuild_dependents(&mut w, &lamp).unwrap();
    assert_eq!(*w.get::<Transform>(a).unwrap(), placed);
    // A non-unit scale is an ordinary override.
    w.get_mut::<Transform>(a).unwrap().scale = Vec3::splat(2.0);
    cache.sync_all(&mut w);
    let ov = &inst_of(&w, a).overrides["1"].set["transform"];
    assert_eq!(ov.keys().collect::<Vec<_>>(), vec!["scale"]);
    // The compact document keeps the placement; it round-trips.
    let doc = document_records(&w, None);
    assert_eq!(doc[0].transform.unwrap().translation, placed.translation);
    let (back, _) = save_load(&w, &mut cache);
    assert_eq!(back.record(a).unwrap(), w.record(a).unwrap());
    // Revert keeps the placement and drops the scale.
    cache.revert(&mut w, a, &OverrideFilter::all()).unwrap();
    let t = *w.get::<Transform>(a).unwrap();
    assert_eq!(
        (t.translation, t.rotation, t.scale),
        (placed.translation, placed.rotation, Vec3::ONE)
    );
    // Apply writes the scale into the prefab, never the placement.
    w.get_mut::<Transform>(a).unwrap().scale = Vec3::splat(3.0);
    let applied = cache
        .apply_to_prefab(&mut w, a, &OverrideFilter::all())
        .unwrap();
    assert_eq!(applied.applied, 1);
    let root = applied
        .prefab
        .entities
        .iter()
        .find(|r| r.id == applied.prefab.root)
        .unwrap();
    let pt = root.transform.unwrap();
    assert_eq!(pt.translation, Vec3::splat(9.0));
    assert_eq!(pt.rotation, glam::Quat::IDENTITY);
    assert_eq!(pt.scale, Vec3::splat(3.0));
}

#[test]
fn old_documents_with_placement_overrides_still_load() {
    let (assets, mut cache) = setup();
    let lamp = write_lamp(&assets, &mut cache);
    let scene = format!(
        r#"(version: 2, entities: [(id: 1, prefab_instance: (path: "{lamp}", entities: {{"1": 1, "2": 2}}, overrides: {{"1": (set: {{"transform": {{"translation": [4.0, 0.0, 0.0]}}}})}}))])"#
    );
    let mut w = SceneFile::from_ron(&scene).unwrap().to_world().unwrap();
    assert!(cache.materialize_instances(&mut w).is_empty());
    let a = EntityId(1);
    assert_eq!(w.get::<Transform>(a).unwrap().translation, Vec3::X * 4.0);
    // The next sync turns it into placement.
    cache.sync_all(&mut w);
    assert!(inst_of(&w, a).overrides.is_empty());
    let doc = document_records(&w, None);
    assert_eq!(doc[0].transform.unwrap().translation, Vec3::X * 4.0);
}

// -------------------------------------------------------------------- fuzzing

/// A small deterministic xorshift generator (no dependencies, reproducible).
struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }

    /// `text` with 1 to 4 random byte edits.
    fn mutate(&mut self, text: &str) -> Option<String> {
        const ALPHABET: &[u8] = b"()[]{},:\"0123456789-.eE /\\ninfaN_xyzabc'#!";
        let mut m = text.as_bytes().to_vec();
        for _ in 0..1 + self.next() % 4 {
            let pos = (self.next() as usize) % m.len().max(1);
            let c = ALPHABET[(self.next() as usize) % ALPHABET.len()];
            match self.next() % 3 {
                0 if pos < m.len() => m[pos] = c,
                1 if pos < m.len() => {
                    m.remove(pos);
                }
                _ => m.insert(pos.min(m.len()), c),
            }
        }
        String::from_utf8(m).ok()
    }
}

#[test]
fn mutated_scene_and_prefab_documents_never_panic() {
    let (assets, mut cache) = setup();
    let lamp = write_lamp(&assets, &mut cache);
    let street = write_street(&assets, &mut cache, &lamp);
    let street_text = String::from_utf8(assets.read(&street).unwrap()).unwrap();
    let mut w = World::new();
    let s = cache
        .instantiate(&mut w, &street, None, None, true)
        .unwrap();
    let bulb = member(&w, s, "2/2");
    w.get_mut::<PointLight>(bulb).unwrap().intensity = 3.0;
    let mut script = Script::new("s.spk");
    script.fields.insert("t".into(), FieldValue::Entity(bulb));
    let e = w.spawn_named("Thing");
    w.insert(e, script).unwrap();
    w.set_parent(e, Some(member(&w, s, "2"))).unwrap();
    cache.sync_all(&mut w);
    let scene_text = SceneFile::from_world_document(&w, "T", Default::default())
        .to_ron()
        .unwrap();
    let mut rng = Rng(0x9E37_79B9_7F4A_7C15);
    for _ in 0..3000 {
        // A mutated scene referencing intact prefabs.
        if let Some(t) = rng.mutate(&scene_text)
            && let Ok((scene, _)) = SceneFile::from_ron_with_warnings(&t)
            && let Ok(mut world) = scene.to_world()
        {
            cache.materialize_instances(&mut world);
            cache.sync_all(&mut world);
            if let Some(r) = instance_roots(&world).first() {
                let _ = cache.list_overrides(&mut world, *r);
                let _ = cache.apply_to_prefab(&mut world, *r, &OverrideFilter::all());
            }
            let (records, _) = cache.document_records(&world, None);
            let _ = SceneFile::from_records("T", Default::default(), records).to_ron();
        }
        // An intact scene referencing a mutated prefab.
        if let Some(t) = rng.mutate(&street_text) {
            assets.write(&street, &t);
            cache.invalidate(&street);
            let mut world = SceneFile::from_ron(&scene_text)
                .unwrap()
                .to_world()
                .unwrap();
            cache.materialize_instances(&mut world);
            cache.sync_all(&mut world);
            let _ = cache.edit_world(&street);
            let _ = cache.document_records(&world, None);
        }
    }
}

#[test]
fn hostile_documents_are_rejected_cleanly() {
    let (assets, mut cache) = setup();
    let lamp = write_lamp(&assets, &mut cache);
    let deep = "[".repeat(100_000) + &"]".repeat(100_000);
    let instance = |body: &str| {
        format!("(version: 2, entities: [(id: 1, prefab_instance: (path: \"{lamp}\", {body}))])")
    };
    let scenes = [
        instance(&format!(
            "overrides: {{\"1\": (set: {{\"name\": {{\"\": {deep}}}}})}}"
        )),
        instance("entities: {\"2\": 18446744073709551615, \"3\": 0}"),
        instance("entities: {\"2\": 1}"),
        instance("overrides: {\"2\": (set: {\"transform\": {\"translation\": \"nope\"}})}"),
        instance(
            "overrides: {\"1\": (set: {\"script\": {\"fields/x/Entity\": 99, \"fields/y\": {\"Entity\": 1}}})}",
        ),
        "(version: 2, entities: [(id: 1, parent: 1)])".to_string(),
        "(version: 2, entities: [(id: 1, parent: 2), (id: 2, parent: 1)])".to_string(),
        "(version: 2, entities: [(id: 18446744073709551615)])".to_string(),
        "(version: 2, entities: [(id: 1, prefab_instance: (path: \"/abs.prefab.ron\"))])"
            .to_string(),
        "(version: 2, entities: [(id: 1, transform: (translation: (nan, inf, -inf)))])".to_string(),
    ];
    for text in &scenes {
        if let Ok((scene, _)) = SceneFile::from_ron_with_warnings(text)
            && let Ok(mut w) = scene.to_world()
        {
            cache.materialize_instances(&mut w);
            cache.sync_all(&mut w);
            let _ = cache.document_records(&w, None);
        }
    }
    let prefabs = [
        "(version: 2, root: 1, entities: [(id: 1, parent: 1)])",
        "(version: 2, root: 2, entities: [(id: 1, parent: 2), (id: 2, parent: 1)])",
        "(version: 2, root: 1, entities: [(id: 1, prefab_instance: (path: \"p/x.prefab.ron\"))])",
        "(version: 2, root: 1, entities: [(id: 1), (id: 2, parent: 1, prefab_instance: (path: \"p/x.prefab.ron\", entities: {\"1\": 1}))])",
        "(version: 2, root: 0, entities: [])",
    ];
    for text in prefabs {
        assets.write("p/x.prefab.ron", text);
        cache.clear();
        let mut w = World::new();
        if let Ok(root) = cache.instantiate(&mut w, "p/x.prefab.ron", None, None, true) {
            let _ = cache.sync_instance(&mut w, root);
        }
        let _ = cache.edit_world("p/x.prefab.ron");
    }
}

// ------------------------------------------------- reverting a deleted child

/// "PlateGate": a root whose script points at its "Panel" child, a "Gate"
/// child whose script field and signal connection point at the same
/// panel, and the "Panel" itself with a child "Hinge".
fn write_plate_gate(assets: &MemAssets, cache: &mut PrefabCache) -> String {
    let mut w = World::new();
    let root = w.spawn_named("PlateGate");
    let gate = w.spawn_named("Gate");
    let panel = w.spawn_named("Panel");
    let hinge = w.spawn_named("Hinge");
    w.set_parent(gate, Some(root)).unwrap();
    w.set_parent(panel, Some(root)).unwrap();
    w.set_parent(hinge, Some(panel)).unwrap();
    let mut rs = Script::new("plate.spk");
    rs.fields.insert("panel".into(), FieldValue::Entity(panel));
    w.insert(root, rs).unwrap();
    let mut gs = Script::new("gate.spk");
    gs.fields.insert("panel".into(), FieldValue::Entity(panel));
    gs.connections.push(SignalConnection {
        signal: "opened".into(),
        target: panel,
        function: "lift".into(),
        ..SignalConnection::default()
    });
    w.insert(gate, gs).unwrap();
    let created = cache
        .create_prefab(&mut w, root, "prefabs/plate_gate.prefab.ron")
        .unwrap();
    assets.write(&created.path, &created.text);
    created.path
}

/// The keys of the gate prefab: root "1", Gate "2", Panel "3", Hinge "4".
fn gate_member(w: &World, root: EntityId, name: &str) -> EntityId {
    let inst = inst_of(w, root);
    *inst
        .entities
        .values()
        .find(|id| w.contains(**id) && w.name(**id) == name)
        .unwrap_or_else(|| panic!("no member {name}"))
}

#[test]
fn reverting_a_deleted_child_restores_it_with_every_reference() {
    let (assets, mut cache) = setup();
    let path = write_plate_gate(&assets, &mut cache);
    let mut w = World::new();
    let root = cache.instantiate(&mut w, &path, None, None, true).unwrap();
    let gate = gate_member(&w, root, "Gate");
    let panel = gate_member(&w, root, "Panel");
    let hinge = gate_member(&w, root, "Hinge");
    // A scene object outside the instance also points at the panel.
    let outsider = w.spawn_named("Lever");
    let mut s = Script::new("lever.spk");
    s.fields.insert("door".into(), FieldValue::Entity(panel));
    w.insert(outsider, s).unwrap();
    let panel_key = inst_of(&w, root)
        .entities
        .iter()
        .find(|(_, id)| **id == panel)
        .map(|(k, _)| k.clone())
        .unwrap();

    // Deleting the panel (and its hinge) is the only override: the
    // dangling references to it are not overrides of their own.
    w.despawn(panel).unwrap();
    cache.sync_instance(&mut w, root).unwrap();
    let data = inst_of(&w, root);
    assert!(data.removed.contains(&panel_key), "{data:?}");
    assert!(data.overrides.is_empty(), "{:?}", data.overrides);
    let listed = cache.list_overrides(&mut w, root).unwrap();
    assert!(
        listed.iter().all(|o| o.kind == OverrideKind::EntityRemoved),
        "{listed:?}"
    );

    // Reverting the deleted entity brings it back under its old id, so
    // the root, its sibling, the outside object and the connection all
    // resolve again, with no new override.
    cache
        .revert(
            &mut w,
            root,
            &OverrideFilter {
                key: Some(panel_key.clone()),
                ..OverrideFilter::default()
            },
        )
        .unwrap();
    assert!(w.contains(panel), "the panel keeps its id");
    assert!(w.contains(hinge), "its child keeps its id");
    assert_eq!(w.name(panel), "Panel");
    assert_eq!(w.parent(hinge), Some(panel));
    assert_eq!(entity_field(&w, root, "panel"), panel);
    assert_eq!(entity_field(&w, gate, "panel"), panel);
    assert_eq!(entity_field(&w, outsider, "door"), panel);
    assert_eq!(w.get::<Script>(gate).unwrap().connections[0].target, panel);
    cache.sync_instance(&mut w, root).unwrap();
    let data = inst_of(&w, root);
    assert!(data.removed.is_empty());
    assert!(data.removed_entities.is_empty());
    assert!(data.overrides.is_empty(), "{:?}", data.overrides);
}

#[test]
fn a_deleted_child_keeps_its_id_through_save_and_load_and_revert_all() {
    let (assets, mut cache) = setup();
    let path = write_plate_gate(&assets, &mut cache);
    let mut w = World::new();
    let root = cache.instantiate(&mut w, &path, None, None, true).unwrap();
    let gate = gate_member(&w, root, "Gate");
    let panel = gate_member(&w, root, "Panel");
    w.despawn(panel).unwrap();
    cache.sync_instance(&mut w, root).unwrap();
    let (mut back, text) = save_load(&w, &mut cache);
    assert!(text.contains("removed_entities"), "{text}");
    // Nothing loaded later takes the deleted panel's id.
    let newcomer = back.spawn_named("Newcomer");
    assert_ne!(newcomer, panel);
    cache
        .revert(&mut back, root, &OverrideFilter::all())
        .unwrap();
    assert!(back.contains(panel));
    assert_eq!(back.name(panel), "Panel");
    assert_eq!(entity_field(&back, gate, "panel"), panel);
    assert_eq!(entity_field(&back, root, "panel"), panel);
    cache.sync_instance(&mut back, root).unwrap();
    assert!(inst_of(&back, root).overrides.is_empty());
}

#[test]
fn a_duplicated_instance_restores_a_deleted_child_with_a_fresh_id() {
    let (assets, mut cache) = setup();
    let path = write_plate_gate(&assets, &mut cache);
    let mut w = World::new();
    let root = cache.instantiate(&mut w, &path, None, None, true).unwrap();
    let panel = gate_member(&w, root, "Panel");
    w.despawn(panel).unwrap();
    cache.sync_instance(&mut w, root).unwrap();
    let copy = w.duplicate(root).unwrap();
    cache.revert(&mut w, copy, &OverrideFilter::all()).unwrap();
    let copy_panel = gate_member(&w, copy, "Panel");
    assert_ne!(copy_panel, panel, "the copy never takes the original's id");
    let copy_gate = gate_member(&w, copy, "Gate");
    assert_eq!(entity_field(&w, copy_gate, "panel"), copy_panel);
    cache.revert(&mut w, root, &OverrideFilter::all()).unwrap();
    assert!(w.contains(panel));
    assert_eq!(
        entity_field(&w, gate_member(&w, root, "Gate"), "panel"),
        panel
    );
}
