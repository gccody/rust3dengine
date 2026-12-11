//! Tests of linked prefab instances.

use std::collections::BTreeMap;
use std::sync::Mutex;
use std::time::{Duration, SystemTime};

use glam::{Vec3, Vec4};

use super::*;
use crate::assets::AssetError;
use crate::scene::SceneFile;
use crate::{
    Camera, FieldValue, GlobalTransform, Material, MeshRenderer, Name, PointLight, Primitive,
    Script, ScriptEntry, SignalConnection, Tags,
};

/// An in-memory asset source whose modification time is a write counter.
#[derive(Debug, Default)]
struct MemAssets {
    files: Mutex<BTreeMap<String, (Vec<u8>, u64)>>,
}

impl MemAssets {
    fn write(&self, path: &str, text: &str) {
        let mut files = self.files.lock().unwrap();
        let version = files.get(path).map(|(_, v)| v + 1).unwrap_or(1);
        files.insert(path.to_string(), (text.as_bytes().to_vec(), version));
    }

    fn remove(&self, path: &str) {
        self.files.lock().unwrap().remove(path);
    }
}

impl AssetSource for MemAssets {
    fn read(&self, path: &str) -> Result<Vec<u8>, AssetError> {
        self.files
            .lock()
            .unwrap()
            .get(path)
            .map(|(b, _)| b.clone())
            .ok_or_else(|| AssetError::NotFound(path.to_string()))
    }
    fn exists(&self, path: &str) -> bool {
        self.files.lock().unwrap().contains_key(path)
    }
    fn list(&self) -> Vec<String> {
        self.files.lock().unwrap().keys().cloned().collect()
    }
    fn modified(&self, path: &str) -> Option<SystemTime> {
        self.files
            .lock()
            .unwrap()
            .get(path)
            .map(|(_, v)| SystemTime::UNIX_EPOCH + Duration::from_secs(*v))
    }
}

fn setup() -> (Arc<MemAssets>, PrefabCache) {
    let assets = Arc::new(MemAssets::default());
    let cache = PrefabCache::new(assets.clone());
    (assets, cache)
}

/// A "Lamp": a root with a mesh and a child point light.
fn lamp_world() -> (World, EntityId, EntityId) {
    let mut w = World::new();
    let root = w.spawn_named("Lamp");
    w.insert(
        root,
        MeshRenderer::primitive(Primitive::Cylinder, Material::color(Vec3::splat(0.5))),
    )
    .unwrap();
    let bulb = w.spawn_named("Bulb");
    w.insert(bulb, PointLight::default()).unwrap();
    w.insert(bulb, Transform::from_translation(Vec3::Y))
        .unwrap();
    w.set_parent(bulb, Some(root)).unwrap();
    (w, root, bulb)
}

/// Writes the lamp prefab to `prefabs/lamp.prefab.ron`.
fn write_lamp(assets: &MemAssets, cache: &mut PrefabCache) -> String {
    let (mut w, root, _) = lamp_world();
    let created = cache
        .create_prefab(&mut w, root, "prefabs/lamp.prefab.ron")
        .unwrap();
    assets.write(&created.path, &created.text);
    created.path
}

/// Edits the prefab file through a world and writes it back.
fn edit_prefab(
    assets: &MemAssets,
    cache: &mut PrefabCache,
    path: &str,
    f: impl FnOnce(&mut World, EntityId),
) {
    let prefab = cache.load(path).unwrap();
    let mut pw = document_world(&prefab.entities).unwrap();
    cache.materialize_instances(&mut pw);
    f(&mut pw, prefab.root);
    let doc = Prefab {
        version: crate::scene::FORMAT_VERSION,
        root: prefab.root,
        entities: document_records(&pw, Some(prefab.root)),
        header: String::new(),
    };
    assets.write(path, &doc.to_ron().unwrap());
}

/// The instance member with prefab key `key`.
fn member(w: &World, root: EntityId, key: &str) -> EntityId {
    w.get::<PrefabInstance>(root).unwrap().entities[key]
}

fn inst_of(w: &World, root: EntityId) -> PrefabInstance {
    (*w.get::<PrefabInstance>(root).unwrap()).clone()
}

fn color(w: &World, id: EntityId) -> Vec4 {
    w.get::<MeshRenderer>(id).unwrap().material.base_color
}

#[test]
fn instantiate_links_and_maps_every_entity() {
    let (assets, mut cache) = setup();
    let path = write_lamp(&assets, &mut cache);
    let mut w = World::new();
    let inst = cache
        .instantiate(
            &mut w,
            &path,
            None,
            Some(Transform::from_translation(Vec3::X)),
            true,
        )
        .unwrap();
    let data = inst_of(&w, inst);
    assert_eq!(data.path, path);
    assert_eq!(data.entities.len(), 2);
    assert_eq!(data.entities["1"], inst);
    let bulb = data.entities["2"];
    assert_eq!(w.parent(bulb), Some(inst));
    assert_eq!(w.name(bulb), "Bulb");
    assert_eq!(w.get::<Transform>(inst).unwrap().translation, Vec3::X);
    // The root's translation is its placement, not an override.
    cache.sync_instance(&mut w, inst).unwrap();
    let data = inst_of(&w, inst);
    assert!(data.overrides.is_empty(), "{:?}", data.overrides);
    // Unlinked instances are plain copies.
    let plain = cache.instantiate(&mut w, &path, None, None, false).unwrap();
    assert!(!w.has::<PrefabInstance>(plain));
    assert_eq!(w.children(plain).len(), 1);
}

/// Instantiating computes the instance's world transforms, under its
/// parent, and touches nothing else: refreshing the whole world per spawn
/// made spawning N prefabs O(N^2).
#[test]
fn instantiate_updates_only_the_instance_transforms() {
    let (assets, mut cache) = setup();
    let path = write_lamp(&assets, &mut cache);
    let mut w = World::new();
    let holder = w.spawn();
    w.insert(
        holder,
        Transform::from_translation(Vec3::new(0.0, 10.0, 0.0)),
    )
    .unwrap();
    let bystander = w.spawn();
    w.insert(bystander, Transform::from_translation(Vec3::Z))
        .unwrap();
    for linked in [false, true] {
        let inst = cache
            .instantiate(
                &mut w,
                &path,
                Some(holder),
                Some(Transform::from_translation(Vec3::X)),
                linked,
            )
            .unwrap();
        let bulb = w.children(inst)[0];
        assert_eq!(
            w.global_transform(inst).translation(),
            Vec3::new(1.0, 10.0, 0.0)
        );
        assert_eq!(
            w.global_transform(bulb).translation(),
            Vec3::new(1.0, 11.0, 0.0)
        );
        // The bystander's cached transform was never computed.
        assert_eq!(w.global_transform(bystander), GlobalTransform::default());
    }
}

#[test]
fn editing_the_prefab_updates_instances_and_keeps_overrides() {
    let (assets, mut cache) = setup();
    let path = write_lamp(&assets, &mut cache);
    let mut w = World::new();
    let a = cache.instantiate(&mut w, &path, None, None, true).unwrap();
    let b = cache.instantiate(&mut w, &path, None, None, true).unwrap();
    // Instance `a` overrides its bulb intensity and its name.
    let bulb_a = member(&w, a, "2");
    w.get_mut::<PointLight>(bulb_a).unwrap().intensity = 99.0;
    w.insert(a, Name("Special Lamp".into())).unwrap();
    cache.sync_instance(&mut w, a).unwrap();

    // The prefab changes: new color, new bulb range and a new child.
    edit_prefab(&assets, &mut cache, &path, |pw, root| {
        pw.get_mut::<MeshRenderer>(root)
            .unwrap()
            .material
            .base_color = Vec4::new(1.0, 0.0, 0.0, 1.0);
        let bulb = pw.children(root)[0];
        pw.get_mut::<PointLight>(bulb).unwrap().range = 3.0;
        pw.get_mut::<PointLight>(bulb).unwrap().intensity = 5.0;
        let shade = pw.spawn_named("Shade");
        pw.set_parent(shade, Some(root)).unwrap();
    });
    assert_eq!(cache.changed_paths(), vec![path.clone()]);
    cache.invalidate(&path);
    let rebuilt = cache.rebuild_dependents(&mut w, &path).unwrap();
    assert_eq!(rebuilt, vec![a, b]);

    for inst in [a, b] {
        assert_eq!(color(&w, inst), Vec4::new(1.0, 0.0, 0.0, 1.0));
        let bulb = member(&w, inst, "2");
        assert_eq!(w.get::<PointLight>(bulb).unwrap().range, 3.0);
        let names: Vec<String> = w.children(inst).iter().map(|c| w.name(*c)).collect();
        assert_eq!(names, vec!["Bulb", "Shade"]);
    }
    // Overrides survive: `a` keeps its intensity and name, `b` follows.
    assert_eq!(
        w.get::<PointLight>(member(&w, a, "2")).unwrap().intensity,
        99.0
    );
    assert_eq!(w.name(a), "Special Lamp");
    assert_eq!(
        w.get::<PointLight>(member(&w, b, "2")).unwrap().intensity,
        5.0
    );
    assert_eq!(w.name(b), "Lamp");
    // The entity ids of existing prefab entities are reused.
    assert_eq!(member(&w, a, "2"), bulb_a);

    // Removing the shade from the prefab removes it from the instances.
    edit_prefab(&assets, &mut cache, &path, |pw, root| {
        let shade = pw.find_by_name("Shade").unwrap();
        pw.despawn(shade).unwrap();
        let _ = root;
    });
    cache.invalidate(&path);
    cache.rebuild_dependents(&mut w, &path).unwrap();
    assert_eq!(w.children(a).len(), 1);
    assert!(w.find_by_name("Shade").is_none());
}

#[test]
fn children_added_to_an_instance_are_kept() {
    let (assets, mut cache) = setup();
    let path = write_lamp(&assets, &mut cache);
    let mut w = World::new();
    let a = cache.instantiate(&mut w, &path, None, None, true).unwrap();
    let bulb = member(&w, a, "2");
    let sticker = w.spawn_named("Sticker");
    w.set_parent(sticker, Some(bulb)).unwrap();
    let infos = cache.list_overrides(&mut w, a).unwrap();
    assert!(
        infos.iter().any(|i| i.kind == OverrideKind::EntityAdded
            && i.entity == Some(sticker)
            && i.key == "2")
    );
    // A prefab change rebuilds the instance; the sticker stays.
    edit_prefab(&assets, &mut cache, &path, |pw, root| {
        pw.insert(root, Tags(vec!["lamp".into()])).unwrap();
    });
    cache.invalidate(&path);
    cache.rebuild_dependents(&mut w, &path).unwrap();
    assert_eq!(w.parent(sticker), Some(bulb));
    assert!(w.get::<Tags>(a).unwrap().contains("lamp"));
    // When the prefab drops the bulb, the sticker moves to the root.
    edit_prefab(&assets, &mut cache, &path, |pw, root| {
        let b = pw.children(root)[0];
        pw.despawn(b).unwrap();
    });
    cache.invalidate(&path);
    cache.rebuild_dependents(&mut w, &path).unwrap();
    assert!(!w.contains(bulb));
    assert_eq!(w.parent(sticker), Some(a));
}

#[test]
fn deleting_a_prefab_entity_in_an_instance_is_an_override() {
    let (assets, mut cache) = setup();
    let path = write_lamp(&assets, &mut cache);
    let mut w = World::new();
    let a = cache.instantiate(&mut w, &path, None, None, true).unwrap();
    let bulb = member(&w, a, "2");
    w.despawn(bulb).unwrap();
    cache.sync_instance(&mut w, a).unwrap();
    assert!(w.get::<PrefabInstance>(a).unwrap().removed.contains("2"));
    // Rebuilding does not bring it back...
    cache.rebuild_instance(&mut w, a).unwrap();
    assert!(w.children(a).is_empty());
    // ...reverting it does.
    let n = cache
        .revert(
            &mut w,
            a,
            &OverrideFilter {
                key: Some("2".into()),
                component: None,
                field: None,
            },
        )
        .unwrap();
    assert_eq!(n, 1);
    assert_eq!(w.children(a).len(), 1);
}

#[test]
fn overrides_are_minimal_json_patches() {
    let (assets, mut cache) = setup();
    let path = write_lamp(&assets, &mut cache);
    let mut w = World::new();
    let a = cache.instantiate(&mut w, &path, None, None, true).unwrap();
    {
        let mut mr = w.get_mut::<MeshRenderer>(a).unwrap();
        mr.material.roughness = 0.1;
        mr.cast_shadows = false;
    }
    w.insert(a, Camera::default()).unwrap();
    let bulb = member(&w, a, "2");
    w.remove::<PointLight>(bulb);
    cache.sync_instance(&mut w, a).unwrap();
    let data = inst_of(&w, a);
    let root_ov = &data.overrides["1"];
    let mr = &root_ov.set["mesh_renderer"];
    assert_eq!(mr.len(), 2);
    // f32 values are written in their shortest form.
    assert_eq!(mr["material/roughness"], serde_json::json!(0.1));
    assert_eq!(mr["cast_shadows"], serde_json::json!(false));
    assert!(
        root_ov.set["camera"].contains_key(""),
        "added components are whole"
    );
    assert!(data.overrides["2"].removed.contains("point_light"));
    let kinds: Vec<OverrideKind> = cache
        .list_overrides(&mut w, a)
        .unwrap()
        .into_iter()
        .map(|i| i.kind)
        .collect();
    assert!(kinds.contains(&OverrideKind::Added));
    assert!(kinds.contains(&OverrideKind::Removed));
    assert!(kinds.contains(&OverrideKind::Modified {
        fields: vec!["cast_shadows".into(), "material/roughness".into()]
    }));
    // Rebuilding from prefab + overrides reproduces the same entities.
    let before: Vec<EntityRecord> = [a, bulb].iter().map(|e| w.record(*e).unwrap()).collect();
    cache.rebuild_instance(&mut w, a).unwrap();
    let after: Vec<EntityRecord> = [a, bulb].iter().map(|e| w.record(*e).unwrap()).collect();
    assert_eq!(before, after);
}

#[test]
fn enum_variant_changes_are_stored_whole() {
    let (assets, mut cache) = setup();
    let path = write_lamp(&assets, &mut cache);
    let mut w = World::new();
    let a = cache.instantiate(&mut w, &path, None, None, true).unwrap();
    w.get_mut::<MeshRenderer>(a).unwrap().mesh = crate::MeshSource::Gltf {
        path: "m.glb".into(),
        node: 2,
    };
    let mut s = Script::new("s.spk");
    s.fields.insert("speed".into(), FieldValue::Float(0.1));
    w.insert(a, s).unwrap();
    cache.sync_instance(&mut w, a).unwrap();
    let data = inst_of(&w, a);
    let mr = &data.overrides["1"].set["mesh_renderer"];
    assert_eq!(
        mr["mesh"],
        serde_json::json!({"Gltf": {"path": "m.glb", "node": 2}})
    );
    // f64 script floats keep full precision.
    let script = &data.overrides["1"].set["script"][""];
    assert_eq!(script["fields"]["speed"]["Float"], serde_json::json!(0.1));
    let before = w.record(a).unwrap();
    cache.rebuild_instance(&mut w, a).unwrap();
    assert_eq!(w.record(a).unwrap(), before);
}

#[test]
fn stale_overrides_are_skipped_with_a_warning() {
    let (assets, mut cache) = setup();
    let path = write_lamp(&assets, &mut cache);
    let mut w = World::new();
    let a = cache.instantiate(&mut w, &path, None, None, true).unwrap();
    let mut inst = inst_of(&w, a);
    inst.overrides.insert(
        "1".into(),
        EntityOverride {
            set: BTreeMap::from([
                (
                    "mesh_renderer".into(),
                    BTreeMap::from([("material/no_such_field".into(), serde_json::json!(1))]),
                ),
                (
                    "warp_drive".into(),
                    BTreeMap::from([(String::new(), serde_json::json!({}))]),
                ),
                (
                    "point_light".into(),
                    BTreeMap::from([("range".into(), serde_json::json!(2.0))]),
                ),
            ]),
            removed: BTreeSet::new(),
        },
    );
    w.insert(a, inst).unwrap();
    let warnings = cache.rebuild_instance(&mut w, a).unwrap();
    assert_eq!(warnings.len(), 3, "{warnings:?}");
    assert!(!w.has::<PointLight>(a));
}

#[test]
fn applying_never_writes_the_root_name() {
    let (assets, mut cache) = setup();
    let path = write_lamp(&assets, &mut cache);
    let mut w = World::new();
    let a = cache.instantiate(&mut w, &path, None, None, true).unwrap();
    let b = cache.instantiate(&mut w, &path, None, None, true).unwrap();
    w.insert(a, Name("Lamp (2)".into())).unwrap();
    w.get_mut::<MeshRenderer>(a).unwrap().material.base_color = Vec4::new(0.0, 0.0, 1.0, 1.0);
    let bulb = member(&w, a, "2");
    w.insert(bulb, Name("Big Bulb".into())).unwrap();
    cache.sync_instance(&mut w, a).unwrap();
    let applied = cache
        .apply_to_prefab(&mut w, a, &OverrideFilter::all())
        .unwrap();
    // The color and the child's name are applied, the root name is not.
    assert_eq!(applied.applied, 2);
    assets.write(&applied.path, &applied.text);
    cache.finish_apply(&mut w, a, &applied).unwrap();
    assert_eq!(w.name(b), "Lamp");
    assert_eq!(w.name(member(&w, b, "2")), "Big Bulb");
    assert_eq!(color(&w, b), Vec4::new(0.0, 0.0, 1.0, 1.0));
    assert_eq!(w.name(a), "Lamp (2)");
    cache.sync_instance(&mut w, a).unwrap();
    assert!(inst_of(&w, a).overrides["1"].set.contains_key("name"));
}

#[test]
fn apply_and_revert_per_component() {
    let (assets, mut cache) = setup();
    let path = write_lamp(&assets, &mut cache);
    let mut w = World::new();
    let a = cache.instantiate(&mut w, &path, None, None, true).unwrap();
    let b = cache.instantiate(&mut w, &path, None, None, true).unwrap();
    w.get_mut::<MeshRenderer>(a).unwrap().material.base_color = Vec4::new(0.0, 1.0, 0.0, 1.0);
    w.insert(a, Name("Green".into())).unwrap();
    let bulb = member(&w, a, "2");
    w.get_mut::<PointLight>(bulb).unwrap().range = 42.0;

    // Apply only the mesh renderer of the root.
    let filter = OverrideFilter {
        key: Some("1".into()),
        component: Some(ComponentKind::MeshRenderer),
        field: None,
    };
    let applied = cache.apply_to_prefab(&mut w, a, &filter).unwrap();
    assert_eq!(applied.applied, 1);
    assets.write(&applied.path, &applied.text);
    cache.finish_apply(&mut w, a, &applied).unwrap();
    // `b` now has the green color too; the name and range stay local to `a`.
    assert_eq!(color(&w, b), Vec4::new(0.0, 1.0, 0.0, 1.0));
    assert_eq!(w.name(b), "Lamp");
    assert_eq!(w.name(a), "Green");
    cache.sync_instance(&mut w, a).unwrap();
    let data = inst_of(&w, a);
    assert!(!data.overrides["1"].set.contains_key("mesh_renderer"));
    assert!(data.overrides["1"].set.contains_key("name"));
    assert!(data.overrides["2"].set.contains_key("point_light"));

    // Revert only the bulb's point light.
    let n = cache
        .revert(
            &mut w,
            a,
            &OverrideFilter {
                key: None,
                component: Some(ComponentKind::PointLight),
                field: None,
            },
        )
        .unwrap();
    assert_eq!(n, 1);
    assert_eq!(
        w.get::<PointLight>(bulb).unwrap().range,
        PointLight::default().range
    );
    assert_eq!(w.name(a), "Green");
    // Revert everything.
    cache.revert(&mut w, a, &OverrideFilter::all()).unwrap();
    assert_eq!(w.name(a), "Lamp");
    cache.sync_instance(&mut w, a).unwrap();
    assert!(w.get::<PrefabInstance>(a).unwrap().overrides.is_empty());
}

#[test]
fn apply_and_revert_one_field() {
    let (assets, mut cache) = setup();
    let path = write_lamp(&assets, &mut cache);
    let mut w = World::new();
    let a = cache.instantiate(&mut w, &path, None, None, true).unwrap();
    let b = cache.instantiate(&mut w, &path, None, None, true).unwrap();
    let bulb = member(&w, a, "2");
    {
        let mut l = w.get_mut::<PointLight>(bulb).unwrap();
        l.range = 42.0;
        l.intensity = 7.0;
    }
    cache.sync_instance(&mut w, a).unwrap();
    let one = |field: &str| OverrideFilter {
        key: Some("2".into()),
        component: Some(ComponentKind::PointLight),
        field: Some(field.into()),
    };
    // Apply the range only: the other instance gets it, the intensity
    // stays an override of `a`.
    let applied = cache.apply_to_prefab(&mut w, a, &one("range")).unwrap();
    assert_eq!(applied.applied, 1);
    assets.write(&applied.path, &applied.text);
    cache.finish_apply(&mut w, a, &applied).unwrap();
    let bulb_b = member(&w, b, "2");
    assert_eq!(w.get::<PointLight>(bulb_b).unwrap().range, 42.0);
    assert_ne!(w.get::<PointLight>(bulb_b).unwrap().intensity, 7.0);
    cache.sync_instance(&mut w, a).unwrap();
    let set = &inst_of(&w, a).overrides["2"].set["point_light"];
    assert!(set.contains_key("intensity") && !set.contains_key("range"));
    // Revert the intensity only.
    let n = cache.revert(&mut w, a, &one("intensity")).unwrap();
    assert_eq!(n, 1);
    let bulb = member(&w, a, "2");
    assert_eq!(
        w.get::<PointLight>(bulb).unwrap().intensity,
        w.get::<PointLight>(bulb_b).unwrap().intensity
    );
    assert_eq!(w.get::<PointLight>(bulb).unwrap().range, 42.0);
    cache.sync_instance(&mut w, a).unwrap();
    assert!(!inst_of(&w, a).overrides.contains_key("2"));
    // A field that is not overridden changes nothing.
    assert_eq!(cache.revert(&mut w, a, &one("color")).unwrap(), 0);
}

#[test]
fn apply_all_includes_removed_and_added_entities() {
    let (assets, mut cache) = setup();
    let path = write_lamp(&assets, &mut cache);
    let mut w = World::new();
    let a = cache.instantiate(&mut w, &path, None, None, true).unwrap();
    let b = cache.instantiate(&mut w, &path, None, None, true).unwrap();
    let bulb = member(&w, a, "2");
    w.despawn(bulb).unwrap();
    let base = w.spawn_named("Base");
    w.set_parent(base, Some(a)).unwrap();
    let foot = w.spawn_named("Foot");
    w.set_parent(foot, Some(base)).unwrap();
    // A reference from the added entity to the instance root is kept; one to
    // an entity outside the instance is cleared in the prefab.
    let outsider = w.spawn_named("Outsider");
    let mut s = Script::new("s.spk");
    s.fields.insert("owner".into(), FieldValue::Entity(a));
    s.fields
        .insert("other".into(), FieldValue::Entity(outsider));
    w.insert(foot, s).unwrap();

    let applied = cache
        .apply_to_prefab(&mut w, a, &OverrideFilter::all())
        .unwrap();
    assert!(!applied.warnings.is_empty());
    assets.write(&applied.path, &applied.text);
    cache.finish_apply(&mut w, a, &applied).unwrap();
    // The other instance lost its bulb and gained the base and foot.
    let names: Vec<String> = w.children(b).iter().map(|c| w.name(*c)).collect();
    assert_eq!(names, vec!["Base"]);
    let b_base = w.children(b)[0];
    let b_foot = w.children(b_base)[0];
    let fields = w.get::<Script>(b_foot).unwrap().fields.clone();
    assert_eq!(fields["owner"], FieldValue::Entity(b));
    assert_eq!(fields["other"], FieldValue::Entity(EntityId::INVALID));
    // The applying instance adopted its own entities instead of duplicating
    // them, and only the outside reference remains an override.
    assert_eq!(w.children(a), vec![base]);
    assert_eq!(w.children(base), vec![foot]);
    cache.sync_instance(&mut w, a).unwrap();
    let data = inst_of(&w, a);
    assert!(data.removed.is_empty());
    assert_eq!(data.overrides.len(), 1, "{:?}", data.overrides);
    assert!(data.entities.values().any(|e| *e == foot));
}

/// A "Street": a root with two nested lamps.
fn write_street(assets: &MemAssets, cache: &mut PrefabCache, lamp: &str) -> String {
    let mut w = World::new();
    let street = w.spawn_named("Street");
    for x in [-2.0, 2.0] {
        let l = cache
            .instantiate(
                &mut w,
                lamp,
                Some(street),
                Some(Transform::from_translation(Vec3::X * x)),
                true,
            )
            .unwrap();
        cache.sync_instance(&mut w, l).unwrap();
    }
    let created = cache
        .create_prefab(&mut w, street, "prefabs/street.prefab.ron")
        .unwrap();
    assets.write(&created.path, &created.text);
    created.path
}

#[test]
fn nested_prefabs_propagate_through_every_level() {
    let (assets, mut cache) = setup();
    let lamp = write_lamp(&assets, &mut cache);
    let street = write_street(&assets, &mut cache, &lamp);
    // The street file stores the lamps as nested instances, not copies.
    let doc = cache.load(&street).unwrap();
    assert_eq!(doc.entities.len(), 3);
    assert_eq!(
        doc.entities
            .iter()
            .filter(|r| r.prefab_instance.is_some())
            .count(),
        2
    );
    let exp = cache.expand(&street).unwrap();
    assert_eq!(exp.entities.len(), 5);
    assert!(exp.dependencies.contains(&lamp));
    assert!(
        exp.get("2/2").is_some(),
        "nested keys: {:?}",
        exp.entities.iter().map(|e| &e.key).collect::<Vec<_>>()
    );

    let mut w = World::new();
    let s = cache
        .instantiate(&mut w, &street, None, None, true)
        .unwrap();
    assert_eq!(w.descendants(s).len(), 4);
    // Only the outermost root is an instance root in the scene.
    assert_eq!(instance_roots(&w), vec![s]);
    let bulb = member(&w, s, "2/2");
    w.get_mut::<PointLight>(bulb).unwrap().color = Vec3::new(1.0, 0.0, 0.0);
    cache.sync_instance(&mut w, s).unwrap();

    // Changing the innermost prefab reaches the street instance.
    edit_prefab(&assets, &mut cache, &lamp, |pw, root| {
        let b = pw.children(root)[0];
        pw.get_mut::<PointLight>(b).unwrap().intensity = 1.5;
    });
    let changed = cache.changed_paths();
    assert_eq!(changed, vec![lamp.clone()]);
    cache.invalidate(&lamp);
    assert_eq!(cache.rebuild_dependents(&mut w, &lamp).unwrap(), vec![s]);
    let other_bulb = member(&w, s, "4/2");
    assert_eq!(w.get::<PointLight>(other_bulb).unwrap().intensity, 1.5);
    assert_eq!(w.get::<PointLight>(bulb).unwrap().intensity, 1.5);
    assert_eq!(
        w.get::<PointLight>(bulb).unwrap().color,
        Vec3::new(1.0, 0.0, 0.0),
        "the scene override survives"
    );
    // Lamp positions (overrides inside the street prefab) are kept.
    let l2 = member(&w, s, "4");
    assert_eq!(w.get::<Transform>(l2).unwrap().translation, Vec3::X * 2.0);
}

#[test]
fn cycles_are_rejected() {
    let (assets, mut cache) = setup();
    let lamp = write_lamp(&assets, &mut cache);
    let street = write_street(&assets, &mut cache, &lamp);
    // Making the lamp contain a street (which contains lamps) is a cycle.
    let mut w = World::new();
    let l = cache.instantiate(&mut w, &lamp, None, None, true).unwrap();
    let s = cache
        .instantiate(&mut w, &street, Some(l), None, true)
        .unwrap();
    let _ = s;
    let err = cache
        .create_prefab(&mut w, l, &lamp)
        .expect_err("cycle must be rejected");
    assert!(matches!(err, PrefabError::Cycle(_)), "{err}");
    // A hand-written file with a cycle fails to expand instead of hanging.
    assets.write(
        "prefabs/self.prefab.ron",
        r#"(version: 2, root: 1, entities: [(id: 1, prefab_instance: (path: "prefabs/self.prefab.ron"))])"#,
    );
    assert!(matches!(
        cache.expand("prefabs/self.prefab.ron"),
        Err(PrefabError::Cycle(_))
    ));
    // In a scene, the broken instance is reported and left alone.
    let mut scene = World::new();
    let r = scene.spawn_named("Broken");
    scene
        .insert(
            r,
            PrefabInstance {
                path: "prefabs/self.prefab.ron".into(),
                ..PrefabInstance::default()
            },
        )
        .unwrap();
    let errors = cache.materialize_instances(&mut scene);
    assert_eq!(errors.len(), 1);
    assert!(scene.contains(r));
}

#[test]
fn nesting_depth_is_bounded() {
    let (assets, mut cache) = setup();
    for i in 0..=MAX_NESTING + 1 {
        let next = if i == MAX_NESTING + 1 {
            String::new()
        } else {
            format!(r#", prefab_instance: (path: "p/{}.prefab.ron")"#, i + 1)
        };
        assets.write(
            &format!("p/{i}.prefab.ron"),
            &format!("(version: 2, root: 1, entities: [(id: 1{next})])"),
        );
    }
    assert!(matches!(
        cache.expand("p/0.prefab.ron"),
        Err(PrefabError::TooDeep(_))
    ));
    assert!(
        cache
            .expand(&format!("p/{}.prefab.ron", MAX_NESTING))
            .is_ok()
    );
}

#[test]
fn unpack_breaks_the_link() {
    let (assets, mut cache) = setup();
    let lamp = write_lamp(&assets, &mut cache);
    let street = write_street(&assets, &mut cache, &lamp);
    let mut w = World::new();
    let s = cache
        .instantiate(&mut w, &street, None, None, true)
        .unwrap();
    let lamp_a = member(&w, s, "2");
    let bulb_a = member(&w, s, "2/2");
    w.get_mut::<PointLight>(bulb_a).unwrap().range = 7.0;
    // Unpacking one level leaves the lamps as linked instances, with the
    // street-level override carried over.
    let nested = cache.unpack(&mut w, s, false).unwrap();
    assert_eq!(nested.len(), 2);
    assert!(!w.has::<PrefabInstance>(s));
    let inst = inst_of(&w, lamp_a);
    assert_eq!(inst.path, lamp);
    assert_eq!(inst.entities["2"], bulb_a);
    assert!(inst.overrides["2"].set.contains_key("point_light"));
    // The lamp's position in the street is its placement, not an override.
    assert!(!inst.overrides.contains_key("1"), "{:?}", inst.overrides);
    let placed = *w.get::<Transform>(lamp_a).unwrap();
    // Rebuilding the unpacked lamp keeps the state and the placement.
    cache.rebuild_instance(&mut w, lamp_a).unwrap();
    assert_eq!(w.get::<PointLight>(bulb_a).unwrap().range, 7.0);
    assert_eq!(*w.get::<Transform>(lamp_a).unwrap(), placed);
    // Unpacking completely leaves plain entities.
    assert!(cache.unpack(&mut w, lamp_a, true).unwrap().is_empty());
    assert!(!w.has::<PrefabInstance>(lamp_a));
    assert!(w.contains(bulb_a));
    assert!(matches!(
        cache.unpack(&mut w, lamp_a, true),
        Err(PrefabError::NotAnInstance(_))
    ));
}

#[test]
fn outside_references_are_cleared_in_prefabs() {
    let (assets, mut cache) = setup();
    let mut w = World::new();
    let camera = w.spawn_named("Camera");
    let enemy = w.spawn_named("Enemy");
    let eye = w.spawn_named("Eye");
    w.set_parent(eye, Some(enemy)).unwrap();
    let mut s = Script::new("enemy.spk");
    s.fields.insert("watch".into(), FieldValue::Entity(camera));
    s.fields.insert("eye".into(), FieldValue::Entity(eye));
    w.insert(enemy, s).unwrap();
    let created = cache
        .create_prefab(&mut w, enemy, "prefabs/enemy.prefab.ron")
        .unwrap();
    assert_eq!(created.warnings.len(), 1, "{:?}", created.warnings);
    let fields = &created.prefab.entities[0].script.as_ref().unwrap().fields;
    assert_eq!(fields["watch"], FieldValue::Entity(EntityId::INVALID));
    assert_eq!(fields["eye"], FieldValue::Entity(EntityId(2)));
    assets.write(&created.path, &created.text);
    cache.store(&created.path, created.prefab.clone(), &created.text);
    cache.link_created(&mut w, enemy, &created).unwrap();
    // The original keeps its camera reference, as an override.
    let inst = inst_of(&w, enemy);
    assert_eq!(
        w.get::<Script>(enemy).unwrap().fields["watch"],
        FieldValue::Entity(camera)
    );
    assert!(inst.overrides["1"].set.contains_key("script"));
    // A new instance in another world points at nothing, not at whatever
    // entity happens to have the camera's id.
    let mut other = World::new();
    let unrelated = other.spawn_named("Unrelated");
    assert_eq!(unrelated, camera, "same id in the other world");
    let copy = cache
        .instantiate(&mut other, &created.path, None, None, true)
        .unwrap();
    let fields = other.get::<Script>(copy).unwrap().fields.clone();
    assert_eq!(fields["watch"], FieldValue::Entity(EntityId::INVALID));
    assert_eq!(fields["eye"], FieldValue::Entity(other.children(copy)[0]));
}

#[test]
fn compact_documents_round_trip_through_files() {
    let (assets, mut cache) = setup();
    let lamp = write_lamp(&assets, &mut cache);
    let street = write_street(&assets, &mut cache, &lamp);
    let mut w = World::new();
    let ground = w.spawn_named("Ground");
    let s = cache
        .instantiate(&mut w, &street, None, None, true)
        .unwrap();
    let l = cache
        .instantiate(
            &mut w,
            &lamp,
            Some(ground),
            Some(Transform::from_translation(Vec3::Z)),
            true,
        )
        .unwrap();
    let bulb = member(&w, s, "4/2");
    w.get_mut::<PointLight>(bulb).unwrap().intensity = 2.0;
    let added = w.spawn_named("Added");
    w.set_parent(added, Some(member(&w, l, "2"))).unwrap();
    // A scene entity referencing a prefab member keeps pointing at it.
    let mut script = Script::new("x.spk");
    script
        .fields
        .insert("bulb".into(), FieldValue::Entity(bulb));
    w.insert(ground, script).unwrap();
    cache.sync_all(&mut w);

    let scene = SceneFile::from_world_document(&w, "T", Default::default());
    // Members are not stored; the roots are reduced to their instance data.
    assert_eq!(scene.entities.len(), 4);
    let root_rec = scene.entities.iter().find(|r| r.id == s).unwrap();
    assert!(root_rec.name.is_none() && root_rec.prefab_instance.is_some());
    let text = scene.to_ron().unwrap();
    let parsed = SceneFile::from_ron(&text).unwrap();
    let mut back = parsed.to_world().unwrap();
    let errors = cache.materialize_instances(&mut back);
    assert!(errors.is_empty(), "{errors:?}");
    assert_eq!(back.entities(), w.entities());
    for id in w.entities() {
        assert_eq!(
            back.record(id).unwrap(),
            w.record(id).unwrap(),
            "entity {id}"
        );
    }
    // Saving again produces the identical file.
    assert_eq!(
        SceneFile::from_world_document(&back, "T", Default::default())
            .to_ron()
            .unwrap(),
        text
    );
}

#[test]
fn missing_prefab_keeps_instance_data() {
    let (assets, mut cache) = setup();
    let mut w = World::new();
    let r = w.spawn_named("Ghost");
    let inst = PrefabInstance {
        path: "prefabs/gone.prefab.ron".into(),
        entities: BTreeMap::from([("1".into(), r), ("2".into(), EntityId(50))]),
        overrides: BTreeMap::from([(
            "1".into(),
            EntityOverride {
                set: BTreeMap::from([(
                    "name".into(),
                    BTreeMap::from([(String::new(), serde_json::json!("Kept"))]),
                )]),
                removed: BTreeSet::new(),
            },
        )]),
        removed: BTreeSet::new(),
        ..PrefabInstance::default()
    };
    w.insert(r, inst.clone()).unwrap();
    let errors = cache.materialize_instances(&mut w);
    assert!(matches!(errors[0].1, PrefabError::Load { .. }));
    assert_eq!(*w.get::<PrefabInstance>(r).unwrap(), inst);
    assert!(cache.sync_instance(&mut w, r).is_err());
    assert_eq!(*w.get::<PrefabInstance>(r).unwrap(), inst);
    // The document keeps the instance data for when the prefab returns.
    let doc = document_records(&w, None);
    assert_eq!(doc[0].prefab_instance.as_ref(), Some(&inst));
    // When the file appears, the failed load is retried and the instance
    // expands with its stored ids and overrides.
    assert!(cache.changed_paths().is_empty());
    assets.write(
        "prefabs/gone.prefab.ron",
        r#"(version: 2, root: 1, entities: [(id: 1, name: "Ghost Prefab"), (id: 2, name: "Tail", parent: 1)])"#,
    );
    let changed = cache.changed_paths();
    assert_eq!(changed, vec!["prefabs/gone.prefab.ron".to_string()]);
    cache.invalidate(&changed[0]);
    assert_eq!(
        cache.rebuild_dependents(&mut w, &changed[0]).unwrap(),
        vec![r]
    );
    assert_eq!(w.name(r), "Kept");
    assert_eq!(w.children(r), vec![EntityId(50)]);
    assert_eq!(w.name(EntityId(50)), "Tail");
    assert!(cache.changed_paths().is_empty());
}

#[test]
fn membership_reports_roots_and_members() {
    let (assets, mut cache) = setup();
    let lamp = write_lamp(&assets, &mut cache);
    let mut w = World::new();
    let a = cache.instantiate(&mut w, &lamp, None, None, true).unwrap();
    let bulb = member(&w, a, "2");
    let m = membership_of(&w, bulb).unwrap();
    assert_eq!((m.root, m.key.as_str(), m.is_root), (a, "2", false));
    assert!(membership_of(&w, a).unwrap().is_root);
    let plain = w.spawn();
    assert!(membership_of(&w, plain).is_none());
    // A prefab can not be created from a member.
    assert!(matches!(
        cache.create_prefab(&mut w, bulb, "prefabs/x.prefab.ron"),
        Err(PrefabError::Invalid(_))
    ));
    assert_eq!(cache.instances_depending_on(&w, &lamp), vec![a]);
}

#[test]
fn duplicated_instances_stay_linked_to_their_own_entities() {
    let (assets, mut cache) = setup();
    let lamp = write_lamp(&assets, &mut cache);
    let mut w = World::new();
    let a = cache.instantiate(&mut w, &lamp, None, None, true).unwrap();
    let copy = w.duplicate(a).unwrap();
    let inst = inst_of(&w, copy);
    assert_eq!(inst.entities["1"], copy);
    assert_eq!(inst.entities["2"], w.children(copy)[0]);
    assert_ne!(inst.entities["2"], member(&w, a, "2"));
    cache.sync_instance(&mut w, copy).unwrap();
    assert!(w.get::<PrefabInstance>(copy).unwrap().overrides.is_empty());
}

#[test]
fn unchanged_files_are_not_reported_as_changed() {
    let (assets, mut cache) = setup();
    let lamp = write_lamp(&assets, &mut cache);
    cache.load(&lamp).unwrap();
    let text = String::from_utf8(assets.read(&lamp).unwrap()).unwrap();
    assets.write(&lamp, &text);
    assert!(cache.changed_paths().is_empty());
    assets.write(&lamp, &text.replace("Lamp", "Lantern"));
    assert_eq!(cache.changed_paths(), vec![lamp]);
}

/// A freshly placed instance whose values differ from the prefab only by
/// float rounding (a scale of `0.6000001` after a reparent) has no
/// overrides; a real change still is one.
#[test]
fn rounding_noise_is_not_an_override() {
    let (assets, mut cache) = setup();
    let lamp = write_lamp(&assets, &mut cache);
    let mut w = World::new();
    let a = cache.instantiate(&mut w, &lamp, None, None, true).unwrap();
    let mut t = *w.get::<Transform>(a).unwrap();
    t.scale *= 1.0 + 1e-7;
    w.insert(a, t).unwrap();
    cache.sync_instance(&mut w, a).unwrap();
    assert!(
        w.get::<PrefabInstance>(a).unwrap().overrides.is_empty(),
        "{:?}",
        w.get::<PrefabInstance>(a).unwrap().overrides
    );
    t.scale *= 1.5;
    w.insert(a, t).unwrap();
    cache.sync_instance(&mut w, a).unwrap();
    assert!(!w.get::<PrefabInstance>(a).unwrap().overrides.is_empty());
}

mod regressions;

#[test]
fn script_lists_and_connections_survive_instancing_and_overrides() {
    let (assets, mut cache) = setup();
    let mut w = World::new();
    let door = w.spawn_named("Door");
    let lamp = w.spawn_named("Lamp");
    w.set_parent(lamp, Some(door)).unwrap();
    let mut s = Script::new("door.spk");
    s.fields.insert("speed".into(), FieldValue::Float(1.0));
    s.connections.push(SignalConnection {
        signal: "opened".into(),
        target: lamp,
        function: "turn_on".into(),
        args: vec![FieldValue::Entity(lamp)],
        ..SignalConnection::default()
    });
    let mut second = ScriptEntry::new("sound.spk");
    second
        .fields
        .insert("me".into(), FieldValue::Entity(lamp));
    s.push(second);
    w.insert(door, s).unwrap();
    let created = cache
        .create_prefab(&mut w, door, "prefabs/door.prefab.ron")
        .unwrap();
    assets.write(&created.path, &created.text);
    let path = created.path.clone();

    let mut world = World::new();
    let a = cache.instantiate(&mut world, &path, None, None, true).unwrap();
    let lamp_a = member(&world, a, "2");
    let sa = (*world.get::<Script>(a).unwrap()).clone();
    // Connection targets and entity fields of every script point into the
    // instance.
    assert_eq!(sa.connections[0].target, lamp_a);
    assert_eq!(sa.connections[0].args[0], FieldValue::Entity(lamp_a));
    assert_eq!(sa.more[0].fields["me"], FieldValue::Entity(lamp_a));

    // The instance adds a third script and changes the second's field.
    {
        let mut s = world.get_mut::<Script>(a).unwrap();
        s.push(ScriptEntry::new("extra.spk"));
        s.more[0]
            .fields
            .insert("volume".into(), FieldValue::Float(0.5));
    }
    cache.sync_instance(&mut world, a).unwrap();
    let ov = &inst_of(&world, a).overrides["1"].set["script"];
    let keys: Vec<&str> = ov.keys().map(String::as_str).collect();
    // The list grew, so `more` is one value; the first script is untouched.
    assert_eq!(keys, ["more"]);

    // A later prefab change to the first script still reaches the instance.
    edit_prefab(&assets, &mut cache, &path, |pw, root| {
        pw.get_mut::<Script>(root)
            .unwrap()
            .fields
            .insert("speed".into(), FieldValue::Float(4.0));
    });
    cache.invalidate(&path);
    cache.rebuild_dependents(&mut world, &path).unwrap();
    let s = (*world.get::<Script>(a).unwrap()).clone();
    assert_eq!(s.fields["speed"], FieldValue::Float(4.0));
    let paths: Vec<&str> = s.slots().map(|x| x.path).collect();
    assert_eq!(paths, ["door.spk", "sound.spk", "extra.spk"]);
    assert_eq!(s.more[0].fields["volume"], FieldValue::Float(0.5));
    assert_eq!(s.connections[0].target, member(&world, a, "2"));
}
