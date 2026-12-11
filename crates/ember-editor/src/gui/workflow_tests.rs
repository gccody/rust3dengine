//! End-to-end tests of editor workflows (the whole layout with real egui
//! events, see [`super::harness`]): the console's details pane, dialogs
//! taking the keyboard, the hierarchy following viewport picks, replace in
//! files.

use egui::{Key, Modifiers, PointerButton};

use super::harness::Harness;
use super::state::{Dialog, Tab};

#[test]
fn the_rename_dialog_takes_the_keyboard_with_the_name_selected() {
    let mut h = Harness::new();
    h.core
        .write_script("scripts/old_name.spk", "fn on_start() {\n}\n", false)
        .unwrap();
    // Focus is somewhere else first: the hierarchy's search field.
    let search = h.find("Search").expect("hierarchy search hint");
    h.click(search.center());
    h.ui.dialog = Some(Dialog::RenameAsset {
        from: "scripts/old_name.spk".into(),
        to: "old_name.spk".into(),
    });
    h.idle();
    // Typing replaces the name and keeps the extension; Enter confirms.
    h.type_text("fresh");
    h.key(Key::Enter, Modifiers::NONE);
    assert!(h.ui.dialog.is_none(), "Enter confirmed");
    assert!(h.core.project_dir.join("scripts/fresh.spk").is_file());
    assert!(!h.core.project_dir.join("scripts/old_name.spk").exists());
    assert_eq!(h.ui.hierarchy.filter, "", "nothing typed behind the dialog");
}

#[test]
fn every_name_dialog_types_into_its_field_at_once() {
    let dialogs = [
        Dialog::NewFolder {
            parent: String::new(),
            name: "New Folder".into(),
        },
        Dialog::NewScene {
            name: "Level".into(),
        },
        Dialog::NewMaterial {
            dir: "materials".into(),
            name: "Material".into(),
        },
        Dialog::NewScript {
            name: "player".into(),
            dir: "scripts".into(),
            template: 0,
            attach_to: None,
        },
    ];
    for dialog in dialogs {
        let mut h = Harness::new();
        h.ui.dialog = Some(dialog);
        h.idle();
        h.type_text("stuff");
        h.idle();
        let name = match h.ui.dialog.as_ref().expect("still open") {
            Dialog::NewFolder { name, .. }
            | Dialog::NewScene { name }
            | Dialog::NewMaterial { name, .. }
            | Dialog::NewScript { name, .. } => name.clone(),
            _ => unreachable!(),
        };
        assert_eq!(name, "stuff");
    }
}

#[test]
fn a_viewport_pick_scrolls_the_hierarchy_to_the_entity() {
    let mut h = Harness::new();
    let ids: Vec<_> = (0..120)
        .map(|i| {
            h.core
                .create_entity(&format!("Thing {i:03}"), None, None)
                .unwrap()
        })
        .collect();
    // A child inside a collapsed parent deep in the list.
    let child = h
        .core
        .create_entity("Deep Child", Some(ids[100]), None)
        .unwrap();
    h.ui.hierarchy.collapsed.insert(ids[100]);
    h.idle();
    let panel = h.panel(&Tab::Hierarchy);
    let visible = |h: &Harness, name: &str| {
        h.find_in(name, panel)
            .is_some_and(|r| r.min.y >= panel.min.y && r.max.y <= panel.max.y)
    };
    assert!(!visible(&h, "Thing 090"));
    // Picks in the viewport select and reveal (as `Action::Pick` does),
    // from the top, from further down and back up again.
    for (id, name) in [
        (ids[90], "Thing 090"),
        (ids[110], "Thing 110"),
        (ids[40], "Thing 040"),
        (child, "Deep Child"),
        (ids[5], "Thing 005"),
    ] {
        h.core.selection.set(Some(id));
        super::hierarchy::reveal(h.core.active_world(), &mut h.ui, id);
        for _ in 0..3 {
            h.idle();
        }
        assert!(visible(&h, name), "{name} scrolled into view");
    }
    assert!(!h.ui.hierarchy.collapsed.contains(&ids[100]), "expanded");
}

#[test]
fn a_click_on_an_object_in_the_viewport_reveals_it_in_the_hierarchy() {
    use ember_runtime::core::glam::{Vec2, Vec3};
    use ember_runtime::core::{MeshRenderer, Transform};
    use ember_runtime::render::{ray_obb, screen_ray};
    use ember_runtime::renderer::Aabb;

    let mut h = Harness::new();
    let ids: Vec<_> = (0..120)
        .map(|i| {
            h.core
                .create_entity(&format!("Thing {i:03}"), None, None)
                .unwrap()
        })
        .collect();
    // A cube inside a collapsed group far down the list, placed under a
    // point of the scene view.
    let rect = h.ui.viewport_rect;
    assert!(rect.width() > 100.0, "the scene view is laid out: {rect:?}");
    let click = rect.min + egui::vec2(rect.width() * 0.3, rect.height() * 0.65);
    let size = Vec2::new(rect.width(), rect.height());
    let local = |p: egui::Pos2| Vec2::new(p.x - rect.min.x, p.y - rect.min.y);
    let cam = h.core.editor_camera.desc();
    let (o, d) = screen_ray(&cam, local(click), size);
    let at = Transform {
        translation: o + d.normalize() * 6.0,
        ..Transform::default()
    };
    let cube = h
        .core
        .create_entity("Deep Cube", Some(ids[100]), Some(at))
        .unwrap();
    h.core
        .edit("mesh", |w, _| {
            w.insert(cube, MeshRenderer::default())
                .map_err(|e| crate::core::EditorError::Invalid(e.to_string()))
        })
        .unwrap();
    h.ui.hierarchy.collapsed.insert(ids[100]);
    h.idle();
    let panel = h.panel(&Tab::Hierarchy);
    let visible = |h: &Harness, name: &str| {
        h.find_in(name, panel)
            .is_some_and(|r| r.min.y >= panel.min.y && r.max.y <= panel.max.y)
    };
    assert!(!visible(&h, "Thing 100"));
    // A real click in the scene view queues the pick; the editor's ray
    // test runs on the GPU (mesh bounds), here on the unit cube's bounds
    // with the same ray; then the editor's own selection step.
    let pick = |h: &mut Harness| {
        h.ui.actions.clear();
        h.click(click);
        let (pos, add, fallback) = h
            .ui
            .actions
            .iter()
            .find_map(|a| match a {
                super::state::Action::Pick { pos, add, fallback } => Some((*pos, *add, *fallback)),
                _ => None,
            })
            .expect("the click queued a pick");
        h.ui.actions.clear();
        let (o, d) = screen_ray(&h.core.editor_camera.desc(), pos, size);
        let world = h.core.active_world();
        let unit = Aabb {
            min: Vec3::splat(-0.5),
            max: Vec3::splat(0.5),
        };
        let mut meshes: Vec<_> = world
            .entities()
            .into_iter()
            .filter(|&id| world.get::<MeshRenderer>(id).is_some())
            .collect();
        meshes.sort_unstable();
        let hit = meshes
            .into_iter()
            .filter_map(|id| {
                ray_obb(o, d, world.global_transform(id).matrix(), unit).map(|t| (id, t))
            })
            .min_by(|a, b| a.1.total_cmp(&b.1))
            .map(|(id, _)| id);
        super::apply_pick(&mut h.core, &mut h.ui, hit, add, fallback);
        for _ in 0..3 {
            h.idle();
        }
    };
    // The first click selects the group and scrolls to it, the second
    // drills down to the cube and expands the group.
    pick(&mut h);
    assert_eq!(h.core.selection.primary(), Some(ids[100]));
    assert!(visible(&h, "Thing 100"), "the group scrolled into view");
    pick(&mut h);
    assert_eq!(h.core.selection.primary(), Some(cube));
    assert!(!h.ui.hierarchy.collapsed.contains(&ids[100]), "expanded");
    assert!(visible(&h, "Deep Cube"), "the cube scrolled into view");
}

#[test]
fn name_selection_keeps_extensions() {
    use super::dialogs::name_selection;
    assert_eq!(name_selection("player.spk", true), 0..6);
    assert_eq!(name_selection("scenes/a.scene.ron", true), 7..8);
    assert_eq!(name_selection(".hidden", true), 0..7);
    assert_eq!(name_selection("noext", true), 0..5);
    assert_eq!(name_selection("héllo.spk", true), 0..5);
    assert_eq!(name_selection("anything.x", false), 0..10);
}

#[test]
fn a_cut_off_console_line_shows_in_full_in_the_details_pane() {
    let mut h = Harness::new();
    h.ui.focus_tab(Tab::Console);
    h.idle();
    let tail = "did `world.find` return nothing? Check the name in the hierarchy";
    for i in 0..40 {
        h.core.log.error(
            "scripts/game.spk",
            format!(
                "entity #10: runtime error: host function `entity.get_float` failed: \
                 invalid entity {i} ({tail}) at scripts/game.spk:30:18"
            ),
        );
    }
    h.idle();
    h.idle();
    // Forty errors with other values are one console line with a count.
    let rows = h.texts_containing("invalid entity");
    assert_eq!(rows.len(), 1, "{rows:?}");
    assert!(h.find("40").is_some(), "the count badge");
    let row = h.find_containing("invalid entity").unwrap();
    let panel = h.panel(&Tab::Console);
    assert!(row.max.x <= panel.max.x + 1.0, "cut to the panel width");
    assert!(row.height() < 24.0, "one line");
    h.click(row.center());
    h.idle();
    assert!(h.ui.console.selected.is_some());
    assert!(
        h.texts_containing(tail)
            .iter()
            .any(|t| t.contains("invalid entity 39")),
        "the details pane shows the whole latest message"
    );
    assert!(h.find_containing("40 times, values vary").is_some());
    // Wrap shows every row in full.
    h.ui.console.selected = None;
    h.ui.console.wrap = true;
    h.idle();
    h.idle();
    let row = h.find_containing("invalid entity").unwrap();
    assert!(row.height() > 24.0, "wrapped over several lines: {row:?}");
}

#[test]
fn replace_in_files_previews_skips_unticked_files_and_undoes() {
    let mut h = Harness::new();
    let src = "fn on_start() {\n    print(\"zork_hp\")\n}\n";
    for p in ["scripts/one.spk", "scripts/two.spk"] {
        h.core.write_script(p, src, false).unwrap();
    }
    // Ctrl+Shift+H opens the panel with the find field focused.
    h.key(Key::H, Modifiers::COMMAND | Modifiers::SHIFT);
    h.idle();
    assert!(h.ui.search.replace.open);
    h.type_text("zork_hp");
    h.key(Key::Enter, Modifiers::NONE);
    h.idle();
    assert_eq!(h.ui.search.results.len(), 2);
    let field = h.find("Replace with").expect("replacement field");
    h.click(field.center());
    h.type_text("zork_health");
    h.idle();
    // The preview shows the replacement next to the struck-out match.
    assert!(
        h.texts_containing("zork_hpzork_health").len() == 2,
        "{:?}",
        h.texts_containing("zork_h")
    );
    // Untick the second file: its checkbox sits before its name.
    let name = h.find_containing("scripts/two.spk").expect("file header");
    h.click(egui::pos2(name.min.x - 10.0, name.center().y));
    h.idle();
    assert!(h.ui.search.replace.excluded.contains("scripts/two.spk"));
    let button = h.find("Replace in 1 file").expect("replace button");
    h.click(button.center());
    h.idle();
    let read = |h: &Harness, p: &str| std::fs::read_to_string(h.core.project_dir.join(p)).unwrap();
    assert!(read(&h, "scripts/one.spk").contains("\"zork_health\""));
    assert_eq!(read(&h, "scripts/two.spk"), src, "left out");
    h.core.undo().unwrap();
    assert_eq!(read(&h, "scripts/one.spk"), src);
}

#[test]
fn the_direct_pick_preference_selects_the_part_itself() {
    let mut h = Harness::new();
    // An empty group (like an imported model's root) with a mesh part.
    let group = h.core.create_entity("Model", None, None).unwrap();
    let part = h.core.create_entity("Wheel", Some(group), None).unwrap();
    h.core
        .edit("mesh", |w, _| {
            w.insert(part, ember_runtime::core::MeshRenderer::default())
                .map_err(|e| crate::core::EditorError::Invalid(e.to_string()))
        })
        .unwrap();
    let world = h.core.active_world();
    assert_eq!(super::click_target(world, part, &[], false), group);
    assert_eq!(super::click_target(world, part, &[group], false), part);
    assert_eq!(super::click_target(world, part, &[], true), part);
    // The preference is saved with the others and old files load without it.
    assert!(!super::state::Prefs::default().direct_pick);
    let (prefs, _) = super::parse_prefs("{\"direct_pick\": true}");
    assert!(prefs.direct_pick);
}

#[test]
fn new_script_from_a_folders_context_menu_lands_in_that_folder() {
    let mut h = Harness::new();
    h.core
        .write_script(
            "scripts/lib/util.spk",
            "fn helper() -> int {\n    return 1\n}\n",
            false,
        )
        .unwrap();
    super::assets::refresh(&mut h.core, &mut h.ui, true);
    h.ui.focus_tab(Tab::Assets);
    h.idle();
    h.idle();
    // Expand the tree down to `lib` by browsing into scripts.
    h.ui.assets.dir = "scripts".into();
    h.idle();
    h.idle();
    let assets = h.panel(&Tab::Assets);
    let lib = h
        .find_in(&format!("{}  lib", super::icons::FOLDER), assets)
        .expect("the lib folder in the tree");
    let label = format!("{}  New", super::icons::PLUS);
    let toolbar_new = h.find(&label).expect("the toolbar's New");
    h.click_with(lib.center(), PointerButton::Secondary);
    h.idle();
    let below_toolbar = egui::Rect::everything_below(toolbar_new.max.y + 1.0);
    let new = h
        .find_in(&label, below_toolbar)
        .expect("the folder's New submenu");
    h.hover(new.center());
    h.idle();
    h.idle();
    let script = h
        .find(&format!("{}  Script…", super::icons::FILE_CODE))
        .expect("Script… item");
    h.click(script.center());
    h.idle();
    match h.ui.dialog.as_ref() {
        Some(Dialog::NewScript { dir, .. }) => assert_eq!(dir, "scripts/lib"),
        other => panic!("New Script dialog expected: {other:?}"),
    }
    // A sub-path in the name creates the folder too.
    h.key(Key::A, Modifiers::COMMAND);
    h.type_text("combat/melee");
    h.idle();
    assert!(
        h.find("scripts/lib/combat/melee.spk").is_some(),
        "the dialog shows the file it creates"
    );
    h.key(Key::Enter, Modifiers::NONE);
    h.idle();
    assert!(h.ui.dialog.is_none());
    assert!(
        h.core
            .project_dir
            .join("scripts/lib/combat/melee.spk")
            .is_file()
    );
    assert_eq!(
        h.ui.assets.dir, "scripts/lib/combat",
        "the browser shows it"
    );
}

#[test]
fn an_unset_entity_field_the_script_uses_says_so_in_the_inspector() {
    let mut h = Harness::new();
    let src = "export var target: entity\nexport var spare: entity\nfn on_update(dt: float) {\n    target.send(1)\n}\n";
    h.core
        .write_script("scripts/sender.spk", src, false)
        .unwrap();
    let id = h.core.create_entity("Sender", None, None).unwrap();
    h.core
        .edit("script", |w, _| {
            w.insert(id, ember_runtime::core::Script::new("scripts/sender.spk"))
                .map_err(|e| crate::core::EditorError::Invalid(e.to_string()))
        })
        .unwrap();
    assert_eq!(
        h.core.script_used_entity_exports("scripts/sender.spk"),
        ["target".to_string()].into_iter().collect()
    );
    h.core.selection.set(Some(id));
    h.ui.focus_tab(Tab::Inspector);
    h.idle();
    h.idle();
    assert!(
        h.find_containing("`target` is not set").is_some(),
        "the used field warns"
    );
    assert!(
        h.find_containing("`spare` is not set").is_none(),
        "an unused one does not"
    );
    // Assigned: the note goes away.
    let other = h.core.create_entity("Target", None, None).unwrap();
    h.core
        .edit("assign", |w, _| {
            let mut s: ember_runtime::core::Script =
                (*w.get::<ember_runtime::core::Script>(id).unwrap()).clone();
            s.fields.insert(
                "target".into(),
                ember_runtime::core::FieldValue::Entity(other),
            );
            w.insert(id, s)
                .map_err(|e| crate::core::EditorError::Invalid(e.to_string()))
        })
        .unwrap();
    h.idle();
    h.idle();
    assert!(h.find_containing("`target` is not set").is_none());
}
