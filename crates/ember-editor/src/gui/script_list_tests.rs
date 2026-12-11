//! The inspector's script list and Events section driven through the whole
//! editor GUI (see [`super::harness`]): several scripts with their own
//! fields, reordering, adding from the project, and wiring a signal to
//! another entity's `pub fn`.

use egui::Rect;
use ember_runtime::core::{EntityId, Script, ScriptEntry};

use super::harness::Harness;
use super::icons;
use super::state::Tab;
use crate::core::EditorError;

fn with_scripts(h: &mut Harness, name: &str, paths: &[&str]) -> EntityId {
    let id = h.core.create_entity(name, None, None).unwrap();
    let script =
        Script::from_entries(paths.iter().map(|p| ScriptEntry::new(*p)).collect()).unwrap();
    h.core
        .edit("scripts", |w, _| {
            w.insert(id, script)
                .map_err(|e| EditorError::Invalid(e.to_string()))
        })
        .unwrap();
    id
}

fn paths(h: &Harness, id: EntityId) -> Vec<String> {
    h.core
        .world
        .get::<Script>(id)
        .map(|s| s.slots().map(|s| s.path.to_string()).collect())
        .unwrap_or_default()
}

fn show(h: &mut Harness, id: EntityId) -> Rect {
    h.core.selection.set(Some(id));
    h.ui.focus_tab(Tab::Inspector);
    h.idle();
    h.idle();
    h.panel(&Tab::Inspector)
}

/// The first `icon` painted on the line of the text `label` (a script's
/// header buttons).
fn icon_on_line(h: &Harness, label: &str, icon: &str) -> Rect {
    let line = h
        .find_containing(label)
        .unwrap_or_else(|| panic!("no `{label}` in {:?}", h.texts()));
    h.texts()
        .iter()
        .find(|(t, r)| t == icon && (r.center().y - line.center().y).abs() < 8.0)
        .map(|(_, r)| *r)
        .unwrap_or_else(|| panic!("no {icon:?} next to `{label}`"))
}

#[test]
fn each_script_of_a_list_shows_its_own_fields_and_can_be_reordered() {
    let mut h = Harness::new();
    h.core
        .write_script(
            "scripts/mover.spk",
            "export var speed: float = 1.0\n",
            false,
        )
        .unwrap();
    h.core
        .write_script(
            "scripts/jumper.spk",
            "export var jump_height: float = 2.0\n",
            false,
        )
        .unwrap();
    let id = with_scripts(&mut h, "Hero", &["scripts/mover.spk", "scripts/jumper.spk"]);
    let inspector = show(&mut h, id);
    assert!(h.find_containing("1. mover.spk").is_some());
    assert!(h.find_containing("2. jumper.spk").is_some());
    assert!(
        h.find_in("Speed", inspector).is_some(),
        "the first script's field"
    );
    assert!(
        h.find_in("Jump height", inspector).is_some(),
        "the second's"
    );

    let down = icon_on_line(&h, "1. mover.spk", icons::ARROW_DOWN);
    h.click(down.center());
    h.idle();
    assert_eq!(paths(&h, id), ["scripts/jumper.spk", "scripts/mover.spk"]);
    assert!(h.find_containing("1. jumper.spk").is_some());

    let remove = icon_on_line(&h, "2. mover.spk", icons::X);
    h.click(remove.center());
    h.idle();
    assert_eq!(paths(&h, id), ["scripts/jumper.spk"]);
    h.idle();
    h.core.undo().unwrap();
    assert_eq!(
        paths(&h, id),
        ["scripts/jumper.spk", "scripts/mover.spk"],
        "removing was one undo step"
    );
}

#[test]
fn add_script_picks_a_project_script_and_a_drop_adds_instead_of_replacing() {
    let mut h = Harness::new();
    for p in ["scripts/a.spk", "scripts/b.spk", "scripts/c.spk"] {
        h.core
            .write_script(p, "fn on_start() {\n}\n", false)
            .unwrap();
    }
    super::assets::refresh(&h.core, &mut h.ui, true);
    let id = with_scripts(&mut h, "Thing", &["scripts/a.spk"]);
    show(&mut h, id);
    let add = h
        .find_containing("Add Script")
        .expect("the Add Script button");
    h.click(add.center());
    h.idle();
    let b = h
        .find_containing("  scripts/b.spk")
        .unwrap_or_else(|| panic!("b.spk in the popup: {:?}", h.texts_containing("spk")));
    h.click(b.center());
    h.idle();
    assert_eq!(paths(&h, id), ["scripts/a.spk", "scripts/b.spk"]);
    // Dropping a script on an entity that runs others adds it (once).
    super::commands::attach_script(&mut h.core, &mut h.ui, id, "scripts/c.spk");
    super::commands::attach_script(&mut h.core, &mut h.ui, id, "scripts/c.spk");
    assert_eq!(
        paths(&h, id),
        ["scripts/a.spk", "scripts/b.spk", "scripts/c.spk"]
    );
    let status =
        h.ui.status
            .as_ref()
            .map(|s| s.0.clone())
            .unwrap_or_default();
    assert!(status.contains("already runs"), "{status}");
}

#[test]
fn add_script_lists_only_attachable_scripts_and_enter_picks_the_match() {
    let mut h = Harness::new();
    for (p, text) in [
        ("scripts/a.spk", "fn on_start() {\n}\n"),
        ("scripts/mover.spk", "var speed: float = 1.0\n"),
        ("scripts/jumper.spk", "fn on_update(dt: float) {\n}\n"),
        (
            "scripts/mathx.spk",
            "const TAU2: float = 12.56\nfn twice(x: float) -> float {\n    return x * 2.0\n}\n",
        ),
    ] {
        h.core.write_script(p, text, false).unwrap();
    }
    assert!(h.core.is_module_script("scripts/mathx.spk"));
    assert!(!h.core.is_module_script("scripts/jumper.spk"), "hooks run");
    assert!(!h.core.is_module_script("scripts/mover.spk"), "state");
    assert_eq!(
        h.core.attachable_scripts(),
        ["scripts/a.spk", "scripts/jumper.spk", "scripts/mover.spk"]
    );
    super::assets::refresh(&h.core, &mut h.ui, true);
    let id = with_scripts(&mut h, "Thing", &["scripts/a.spk"]);
    show(&mut h, id);
    let add = h
        .find_containing("Add Script")
        .expect("the Add Script button");
    h.click(add.center());
    h.idle();
    assert!(h.find_containing("  scripts/mover.spk").is_some());
    assert!(
        h.find_containing("  scripts/mathx.spk").is_none(),
        "modules are not offered"
    );
    assert!(
        h.find_containing("1 module not listed").is_some(),
        "{:?}",
        h.texts_containing("module")
    );
    // Typing narrows the list; Enter picks the only match.
    h.type_text("jump");
    h.idle();
    assert!(h.find_containing("  scripts/mover.spk").is_none());
    h.key(egui::Key::Enter, egui::Modifiers::NONE);
    h.idle();
    assert_eq!(paths(&h, id), ["scripts/a.spk", "scripts/jumper.spk"]);
    // The search starts empty again; a.spk and jumper.spk are on the
    // entity already, so the keyboard only moves among the others (Down
    // stops at the last one).
    let add = h
        .find_containing("Add Script")
        .expect("the Add Script button");
    h.click(add.center());
    h.idle();
    h.key(egui::Key::ArrowDown, egui::Modifiers::NONE);
    h.key(egui::Key::Enter, egui::Modifiers::NONE);
    h.idle();
    assert_eq!(
        paths(&h, id),
        ["scripts/a.spk", "scripts/jumper.spk", "scripts/mover.spk"]
    );
}

#[test]
fn asset_pickers_pick_with_enter_and_show_missing_files() {
    let mut h = Harness::new();
    for p in ["scripts/a.spk", "scripts/bee.spk"] {
        h.core
            .write_script(p, "fn on_start() {\n}\n", false)
            .unwrap();
    }
    super::assets::refresh(&h.core, &mut h.ui, true);
    let id = with_scripts(&mut h, "Thing", &["scripts/gone.spk"]);
    show(&mut h, id);
    assert!(
        h.find_containing("gone.spk (missing)").is_some(),
        "{:?}",
        h.texts_containing("gone")
    );
    let field = h.find_containing("gone.spk (missing)").unwrap();
    h.click(field.center());
    h.idle();
    h.type_text("bee");
    h.idle();
    h.key(egui::Key::Enter, egui::Modifiers::NONE);
    h.idle();
    assert_eq!(paths(&h, id), ["scripts/bee.spk"]);
}

#[test]
fn a_signal_is_wired_to_a_fitting_function_and_says_when_it_breaks() {
    let mut h = Harness::new();
    h.core
        .write_script("scripts/door.spk", "signal opened()\n", false)
        .unwrap();
    h.core
        .write_script(
            "scripts/lamp.spk",
            "pub fn turn_on() {\n}\npub fn list(items: [int]) {\n}\n",
            false,
        )
        .unwrap();
    let door = with_scripts(&mut h, "Door", &["scripts/door.spk"]);
    let lamp = with_scripts(&mut h, "Lamp", &["scripts/lamp.spk"]);
    show(&mut h, door);
    assert!(
        h.find_containing("opened()").is_some(),
        "the signal is listed"
    );
    let connect = h.find_containing("Connect").expect("Connect button");
    h.click(connect.center());
    h.idle();
    h.idle();
    let conns = |h: &Harness| {
        h.core
            .world
            .get::<Script>(door)
            .unwrap()
            .connections
            .clone()
    };
    assert_eq!(conns(&h).len(), 1);
    assert!(h.find_containing("pick a target entity").is_some());
    // The target (the entity picker is a reflect::entity_field, tested on
    // its own).
    h.core
        .edit("target", |w, _| {
            let mut s = (*w.get::<Script>(door).unwrap()).clone();
            s.connections[0].target = lamp;
            w.insert(door, s)
                .map_err(|e| EditorError::Invalid(e.to_string()))
        })
        .unwrap();
    h.idle();
    h.idle();
    let pick = h
        .find_containing("Pick a function")
        .expect("function picker");
    h.click(pick.center());
    h.idle();
    assert!(
        h.find_containing("list(").is_none(),
        "a function taking an array cannot be connected"
    );
    let f = h
        .find_containing("turn_on()   (lamp.spk)")
        .expect("turn_on offered");
    h.click(f.center());
    h.idle();
    assert_eq!(conns(&h)[0].function, "turn_on");
    assert!(h.core.connection_problems(door).is_empty());
    // The lamp's script loses the function: the connection says so.
    h.core
        .write_script("scripts/lamp.spk", "pub fn other() {\n}\n", false)
        .unwrap();
    h.idle();
    h.idle();
    assert!(
        h.find_containing("has a `pub fn turn_on`").is_some(),
        "{:?}",
        h.texts_containing("turn_on")
    );
}

#[test]
fn a_handle_field_on_an_entity_without_the_script_warns() {
    let mut h = Harness::new();
    h.core
        .write_script("scripts/door.spk", "signal opened()\n", false)
        .unwrap();
    h.core
        .write_script(
            "scripts/alarm.spk",
            "import \"scripts/door.spk\"\nexport var watched: door\n",
            false,
        )
        .unwrap();
    let door = with_scripts(&mut h, "Door", &["scripts/door.spk"]);
    let rock = h.core.create_entity("Rock", None, None).unwrap();
    let alarm = with_scripts(&mut h, "Alarm", &["scripts/alarm.spk"]);
    let point_at = |h: &mut Harness, target: EntityId| {
        h.core
            .edit("point", |w, _| {
                let mut s = (*w.get::<Script>(alarm).unwrap()).clone();
                s.fields.insert(
                    "watched".into(),
                    ember_runtime::core::FieldValue::Entity(target),
                );
                w.insert(alarm, s)
                    .map_err(|e| EditorError::Invalid(e.to_string()))
            })
            .unwrap();
        h.idle();
        h.idle();
    };
    show(&mut h, alarm);
    point_at(&mut h, rock);
    assert!(
        h.find_containing("\"Rock\" does not run door.spk")
            .is_some(),
        "{:?}",
        h.texts_containing("door")
    );
    point_at(&mut h, door);
    assert!(h.find_containing("does not run").is_none());
}

#[test]
fn play_mode_shows_every_script_variable_live_and_read_only() {
    let mut h = Harness::new();
    h.core
        .write_script(
            "scripts/hp.spk",
            "export var speed: float = 2.0\npub var health: int = 10\nvar mood: str = \"calm\"\nlet LIMIT: int = 3\nfn on_update(dt: float) {\n    health -= 1\n    mood = \"angry\"\n}\n",
            false,
        )
        .unwrap();
    let id = with_scripts(&mut h, "Hero", &["scripts/hp.spk"]);
    h.core.start_play().unwrap();
    h.core.tick(1.0 / 60.0);
    h.core.tick(1.0 / 60.0);
    show(&mut h, id);
    assert!(
        h.find_containing("Variables (3, read-only)").is_some(),
        "{:?}",
        h.texts_containing("Variables")
    );
    for (name, kind) in [
        ("health", "pub var int"),
        ("mood", "var str"),
        ("LIMIT", "let int"),
    ] {
        assert!(h.find(name).is_some(), "{name} listed");
        assert!(h.find(kind).is_some(), "{kind} shown");
    }
    assert!(h.find("8").is_some(), "health is live: {:?}", h.texts());
    assert!(h.find("\"angry\"").is_some());
    // The next frame's value shows without touching anything.
    h.core.tick(1.0 / 60.0);
    h.idle();
    assert!(h.find("7").is_some());
    h.core.stop_play();
    h.idle();
    assert!(
        h.find_containing("read-only").is_none(),
        "edit mode shows exports only"
    );
}
