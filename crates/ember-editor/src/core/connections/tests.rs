use std::collections::HashMap;

use super::*;

const HEALTH: &str = "import \"scripts/health.spk\"\nsignal died(by: entity)\nexport var max_health: float = 10.0\npub fn take_hit(by: entity) {\n    died.emit(by)\n}\nfn on_start() {\n    self.script(health).take_hit(self)\n}\n";
const GRUNT: &str = "import \"scripts/health.spk\"\nfn on_start() {\n    let h = self.script(health)\n    h.take_hit(self)\n    h.died.connect(on_died)\n}\nfn on_died(by: entity) {\n}\n";
const LAMP: &str = "pub fn take_hit(by: entity) {\n}\n";
const PLATE: &str = "signal pressed(by: entity)\n";

fn at(text: &str, word: &str, n: usize) -> usize {
    text.match_indices(word).nth(n).unwrap().0
}

fn connect(core: &mut EditorCore, from: EntityId, to: EntityId, signal: &str, function: &str) {
    core.connect_signal(
        from,
        0,
        SignalConnection {
            signal: signal.into(),
            target: to,
            function: function.into(),
            ..SignalConnection::default()
        },
    )
    .unwrap();
}

fn functions(core: &EditorCore, id: EntityId) -> Vec<(String, String)> {
    core.world
        .get::<Script>(id)
        .map(|s| {
            s.slots()
                .flat_map(|s| s.connections.iter())
                .map(|c| (c.signal.clone(), c.function.clone()))
                .collect()
        })
        .unwrap_or_default()
}

/// A project whose open scene `main` has Plate → Guard.take_hit (stored in
/// the scene), Plate → Lamp.take_hit (another script's function of the same
/// name) and an instance of `prefabs/gate.prefab.ron` (whose own Plate →
/// Guard connection lives in the prefab); `scenes/other.scene.ron` on disk
/// has one more Plate → Guard connection.
struct Project {
    _dir: tempfile::TempDir,
    core: EditorCore,
    plate: EntityId,
    guard: EntityId,
    lamp: EntityId,
    gate: EntityId,
}

fn project() -> Project {
    let dir = tempfile::tempdir().unwrap();
    let mut core = EditorCore::open(dir.path(), true).unwrap();
    for (p, s) in [
        ("scripts/health.spk", HEALTH),
        ("scripts/grunt.spk", GRUNT),
        ("scripts/lamp.spk", LAMP),
        ("scripts/plate.spk", PLATE),
    ] {
        core.write_script(p, s, false).unwrap();
    }
    // The other scene, saved to disk.
    core.new_scene("scenes/other.scene.ron", "Other").unwrap();
    let p = core.create_entity("Plate", None, None).unwrap();
    let g = core.create_entity("Guard", None, None).unwrap();
    core.attach_script(p, "scripts/plate.spk").unwrap();
    core.attach_script(g, "scripts/health.spk").unwrap();
    connect(&mut core, p, g, "pressed", "take_hit");
    core.save_scene(None).unwrap();

    core.new_scene("scenes/level.scene.ron", "Level").unwrap();
    let plate = core.create_entity("Plate", None, None).unwrap();
    let guard = core.create_entity("Guard", None, None).unwrap();
    let lamp = core.create_entity("Lamp", None, None).unwrap();
    core.attach_script(plate, "scripts/plate.spk").unwrap();
    core.attach_script(guard, "scripts/health.spk").unwrap();
    core.attach_script(lamp, "scripts/lamp.spk").unwrap();
    connect(&mut core, plate, guard, "pressed", "take_hit");
    connect(&mut core, plate, lamp, "pressed", "take_hit");
    core.edit("Set field", |w, _| {
        let mut s = (*w.get::<Script>(guard).unwrap()).clone();
        s.fields.insert(
            "max_health".into(),
            ember_runtime::core::FieldValue::Float(5.0),
        );
        w.insert(guard, s).map_err(|e| invalid(e.to_string()))
    })
    .unwrap();
    let gate = core.create_entity("Gate", None, None).unwrap();
    let gp = core.create_entity("Plate", Some(gate), None).unwrap();
    let gg = core.create_entity("Guard", Some(gate), None).unwrap();
    core.attach_script(gp, "scripts/plate.spk").unwrap();
    core.attach_script(gg, "scripts/health.spk").unwrap();
    connect(&mut core, gp, gg, "pressed", "take_hit");
    core.create_prefab(gate, "prefabs/gate.prefab.ron").unwrap();
    core.save_scene(None).unwrap();
    Project {
        _dir: dir,
        core,
        plate,
        guard,
        lamp,
        gate,
    }
}

#[test]
fn references_reach_handles_scenes_and_prefabs_but_not_same_named_functions() {
    let p = project();
    let none = HashMap::new();
    let (hit, refs) = p
        .core
        .script_references(
            "scripts/health.spk",
            HEALTH,
            at(HEALTH, "take_hit", 0),
            &none,
        )
        .unwrap()
        .unwrap();
    assert_eq!(hit.info.key.kind, SymbolKind::Function);
    let scripts: Vec<&str> = refs
        .iter()
        .filter(|r| r.site.is_none())
        .map(|r| r.location.path.as_str())
        .collect();
    assert_eq!(
        scripts,
        [
            "scripts/grunt.spk",
            "scripts/health.spk",
            "scripts/health.spk"
        ],
        "{refs:#?}"
    );
    let docs: Vec<(&str, bool)> = refs
        .iter()
        .filter_map(|r| r.site.as_ref())
        .map(|s| (s.document.as_str(), s.open))
        .collect();
    assert_eq!(
        docs,
        [
            ("scenes/level.scene.ron", true),
            ("prefabs/gate.prefab.ron", false),
            ("scenes/other.scene.ron", false),
        ],
        "the instance member's connection is listed once, in its prefab; the lamp's never"
    );
    let main = refs
        .iter()
        .find(|r| r.site.as_ref().is_some_and(|s| s.open))
        .unwrap();
    assert!(
        main.text.contains("Plate.pressed → Guard.take_hit()"),
        "{}",
        main.text
    );
    let other = refs
        .iter()
        .find(|r| r.location.path == "scenes/other.scene.ron")
        .unwrap();
    let text = std::fs::read_to_string(p._dir.path().join("scenes/other.scene.ron")).unwrap();
    assert_eq!(
        &text[other.location.start..other.location.end],
        "take_hit",
        "the location points at the name in the file"
    );

    // Hover and go to definition through a handle reach the declaration.
    let h = p
        .core
        .script_symbol_at("scripts/grunt.spk", GRUNT, at(GRUNT, "take_hit", 0), &none)
        .unwrap()
        .unwrap();
    let def = h.info.definition.unwrap();
    assert_eq!((def.path.as_str(), def.line), ("scripts/health.spk", 4));
    assert!(
        h.info.detail.contains("take_hit(by: entity)"),
        "{}",
        h.info.detail
    );
}

#[test]
fn renaming_a_pub_fn_updates_handles_connections_in_every_document_as_one_step() {
    let mut p = project();
    let none = HashMap::new();
    let plan = p
        .core
        .plan_rename(
            "scripts/health.spk",
            HEALTH,
            at(HEALTH, "take_hit", 0),
            "hurt",
            &none,
        )
        .unwrap();
    assert!(plan.errors.is_empty(), "{:?}", plan.errors);
    let files: Vec<&str> = plan.files.iter().map(|f| f.path.as_str()).collect();
    assert_eq!(files, ["scripts/grunt.spk", "scripts/health.spk"]);
    let docs: Vec<&str> = plan.documents.iter().map(|d| d.path.as_str()).collect();
    assert_eq!(docs, ["prefabs/gate.prefab.ron", "scenes/other.scene.ron"]);
    assert_eq!(plan.open_sites.len(), 1);
    assert_eq!(plan.document_count(), 3);

    let disk: Vec<String> = plan.files.iter().map(|f| f.path.clone()).collect();
    p.core.apply_rename(&plan, &disk).unwrap();
    assert_eq!(
        functions(&p.core, p.plate),
        [
            ("pressed".to_string(), "hurt".to_string()),
            ("pressed".to_string(), "take_hit".to_string()),
        ],
        "the lamp's own take_hit is another function"
    );
    assert!(
        p.core
            .connection_problems(p.plate)
            .iter()
            .all(|(_, i, _)| *i != 0)
    );
    let member = p
        .core
        .world
        .descendants(p.gate)
        .into_iter()
        .find(|e| p.core.world.name(*e) == "Plate")
        .unwrap();
    assert_eq!(
        functions(&p.core, member)[0].1,
        "hurt",
        "rebuilt from the prefab"
    );
    let read = |rel: &str| std::fs::read_to_string(p._dir.path().join(rel)).unwrap();
    assert!(read("prefabs/gate.prefab.ron").contains("function: \"hurt\""));
    assert!(read("scenes/other.scene.ron").contains("function: \"hurt\""));
    assert!(read("scripts/grunt.spk").contains("h.hurt(self)"));
    assert!(
        p.core
            .lint_script_source("scripts/grunt.spk", &read("scripts/grunt.spk"))
            .iter()
            .all(|d| !d.is_error())
    );

    // One undo puts everything back.
    p.core.undo().unwrap();
    assert_eq!(functions(&p.core, p.plate)[0].1, "take_hit");
    assert!(read("prefabs/gate.prefab.ron").contains("function: \"take_hit\""));
    assert!(read("scenes/other.scene.ron").contains("function: \"take_hit\""));
    assert_eq!(read("scripts/health.spk"), HEALTH);
}

#[test]
fn renaming_signals_and_exported_fields_follows_into_documents() {
    let mut p = project();
    let none = HashMap::new();
    let plan = p
        .core
        .plan_rename(
            "scripts/plate.spk",
            PLATE,
            at(PLATE, "pressed", 0),
            "stepped_on",
            &none,
        )
        .unwrap();
    assert_eq!(plan.document_count(), 4, "main (2), prefab, other");
    let disk: Vec<String> = plan.files.iter().map(|f| f.path.clone()).collect();
    p.core.apply_rename(&plan, &disk).unwrap();
    assert!(
        functions(&p.core, p.plate)
            .iter()
            .all(|(s, _)| s == "stepped_on")
    );
    assert!(p.core.connection_problems(p.plate).is_empty());

    let plan = p
        .core
        .plan_rename(
            "scripts/health.spk",
            HEALTH,
            at(HEALTH, "max_health", 0),
            "hp_max",
            &none,
        )
        .unwrap();
    assert_eq!(plan.open_sites.len(), 1);
    let disk: Vec<String> = plan.files.iter().map(|f| f.path.clone()).collect();
    p.core.apply_rename(&plan, &disk).unwrap();
    let s = p.core.world.get::<Script>(p.guard).unwrap().clone();
    assert!(s.fields.contains_key("hp_max") && !s.fields.contains_key("max_health"));
    let _ = p.lamp;
}

#[test]
fn a_rename_is_refused_only_for_errors_it_introduces() {
    let mut p = project();
    let none = HashMap::new();
    let broken = format!("{GRUNT}fn oops() {{\n    let x: int = \"no\"\n}}\n");
    p.core
        .write_script("scripts/grunt.spk", &broken, true)
        .unwrap();
    let plan = p
        .core
        .plan_rename(
            "scripts/health.spk",
            HEALTH,
            at(HEALTH, "take_hit", 0),
            "hurt",
            &none,
        )
        .unwrap();
    assert!(
        plan.errors.is_empty(),
        "the old mistake is not the rename's: {:?}",
        plan.errors
    );
    // A clash is.
    let plan = p
        .core
        .plan_rename(
            "scripts/grunt.spk",
            &broken,
            at(&broken, "on_died", 1),
            "oops",
            &none,
        )
        .unwrap();
    assert!(!plan.errors.is_empty());
    assert!(
        plan.errors
            .iter()
            .all(|e| e.starts_with("scripts/grunt.spk:")),
        "{:?}",
        plan.errors
    );
}

#[test]
fn the_connections_list_covers_the_open_scene_and_prefab_files() {
    let p = project();
    let rows = p.core.all_connections();
    let open: Vec<&ConnectionRow> = rows.iter().filter(|r| r.open).collect();
    assert_eq!(open.len(), 3, "{rows:#?}");
    let prefab: Vec<&ConnectionRow> = rows.iter().filter(|r| !r.open).collect();
    assert_eq!(prefab.len(), 1);
    assert_eq!(prefab[0].document, "prefabs/gate.prefab.ron");
    assert_eq!(prefab[0].target_path, "Gate / Guard");
    assert_eq!(
        prefab[0].target_script.as_deref(),
        Some("scripts/health.spk")
    );
    let lamp = open.iter().find(|r| r.target == p.lamp).unwrap();
    assert_eq!(lamp.target_path, "Lamp");
    assert_eq!(lamp.target_script.as_deref(), Some("scripts/lamp.spk"));
    assert!(lamp.problem.is_none());
    let member = open
        .iter()
        .find(|r| r.emitter_path == "Gate / Plate")
        .unwrap();
    assert_eq!(member.target_path, "Gate / Guard");
}
