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
    // The group is picked as one object (like an imported model).
    h.core
        .set_editor_flags(&[ids[100]], "Select as group", |f| f.select_as_group = true)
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
    // A selection root (like an imported model's root) with a mesh part.
    let group = h.core.create_entity("Model", None, None).unwrap();
    h.core
        .set_editor_flags(&[group], "Select as group", |f| f.select_as_group = true)
        .unwrap();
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
fn dragging_a_row_to_the_bottom_edge_scrolls_to_far_rows() {
    use egui::{Event, PointerButton};
    let mut h = Harness::new();
    let ids: Vec<_> = (0..150)
        .map(|i| {
            h.core
                .create_entity(&format!("Row {i:03}"), None, None)
                .unwrap()
        })
        .collect();
    h.idle();
    let panel = h.panel(&Tab::Hierarchy);
    let from = h.find_in("Row 000", panel).unwrap().center();
    assert!(h.find_in("Row 120", panel).is_none(), "off screen at first");
    h.hover(from);
    h.press_at(from, PointerButton::Primary);
    // Down to the bottom edge of the list, and hold there.
    let edge = egui::pos2(from.x, panel.max.y - 6.0);
    for i in 1..=6 {
        let p = from + (edge - from) * (i as f32 / 6.0);
        h.frame(vec![Event::PointerMoved(p)]);
    }
    // Held until the list's end shows (scrolling stops there).
    for _ in 0..400 {
        h.frame(vec![Event::PointerMoved(edge)]);
        if h.find_in("Row 149", panel).is_some() {
            break;
        }
    }
    assert!(
        h.find_in("Row 149", panel).is_some(),
        "the list scrolled while the drag held at its edge"
    );
    // Away from the edge the list stops; drop onto the middle of a far
    // row: it becomes the parent.
    let mut target = h.find_in("Row 140", panel).unwrap().center();
    for _ in 0..4 {
        h.frame(vec![Event::PointerMoved(target)]);
        target = h.find_in("Row 140", panel).unwrap().center();
    }
    h.release_at(target, PointerButton::Primary);
    h.idle();
    assert_eq!(h.core.world.parent(ids[0]), Some(ids[140]));
    // The other roots kept their order.
    let mut roots = h.core.world.roots_ordered();
    roots.retain(|r| ids.contains(r));
    assert_eq!(roots, ids[1..].to_vec());
}

#[test]
fn folders_and_locks_in_the_hierarchy() {
    use super::commands::Command;
    use ember_runtime::core::glam::Vec3;
    use ember_runtime::core::{MeshRenderer, Transform};
    let mut h = Harness::new();
    let a = h.core.create_entity("Rock A", None, None).unwrap();
    let b = h.core.create_entity("Rock B", None, None).unwrap();
    let c = h.core.create_entity("Hero", None, None).unwrap();
    h.core
        .edit("place", |w, _| {
            w.insert(a, Transform::from_translation(Vec3::new(3.0, 0.0, 1.0)))
                .unwrap();
            w.insert(a, MeshRenderer::default()).unwrap();
            Ok(())
        })
        .unwrap();
    h.core.selection.set_many(vec![a, b]);
    h.idle();
    // Move to New Folder: a folder at the root holding both rocks, renamed
    // right away, nothing moved.
    super::commands::run(
        Command::MoveToNewFolder,
        &h.ctx.clone(),
        &mut h.core,
        &mut h.ui,
    );
    h.idle();
    let folder = h.core.world.parent(a).expect("in a folder");
    assert!(h.core.world.is_folder(folder));
    assert_eq!(h.core.world.parent(b), Some(folder));
    assert_eq!(h.core.world.parent(c), None);
    assert!(
        h.core
            .world
            .global_transform(a)
            .translation()
            .abs_diff_eq(Vec3::new(3.0, 0.0, 1.0), 1e-5)
    );
    assert!(matches!(&h.ui.renaming, Some((id, _)) if *id == folder));
    h.type_text("Scenery");
    h.key(Key::Enter, Modifiers::NONE);
    h.idle();
    assert_eq!(h.core.world.name(folder), "Scenery");
    // The folder row's lock locks both rocks against picking; one undo.
    let panel = h.panel(&Tab::Hierarchy);
    let row = h.find_in("Scenery", panel).unwrap();
    let lock = egui::pos2(panel.max.x - 34.0 - 4.0, row.center().y);
    h.hover(lock);
    h.click(lock);
    h.idle();
    assert!(
        h.core.world.editor_flags(folder).locked,
        "{:?}",
        h.ui.status
    );
    assert!(h.core.world.is_pick_locked(a) && h.core.world.is_pick_locked(b));
    assert!(!h.core.world.is_pick_locked(c));
    h.core.undo().unwrap();
    assert!(!h.core.world.is_pick_locked(a));
}

#[test]
fn model_and_prefab_insides_start_collapsed() {
    let mut h = Harness::new();
    let model = h.core.create_entity("Truck", None, None).unwrap();
    h.core
        .set_editor_flags(&[model], "Select as group", |f| f.select_as_group = true)
        .unwrap();
    h.core.create_entity("Wheel FL", Some(model), None).unwrap();
    let plain = h.core.create_entity("Player", None, None).unwrap();
    h.core
        .create_entity("Camera Rig", Some(plain), None)
        .unwrap();
    h.idle();
    let panel = h.panel(&Tab::Hierarchy);
    assert!(h.find_in("Truck", panel).is_some());
    assert!(
        h.find_in("Wheel FL", panel).is_none(),
        "the model starts collapsed"
    );
    assert!(
        h.find_in("Camera Rig", panel).is_some(),
        "plain parents start open"
    );
    // Opening it sticks; selecting a part reveals it.
    super::hierarchy::set_open(&mut h.ui, model, true);
    h.idle();
    assert!(h.find_in("Wheel FL", panel).is_some());
    super::hierarchy::set_open(&mut h.ui, model, false);
    h.idle();
    assert!(h.find_in("Wheel FL", panel).is_none());
}

#[test]
fn an_overridden_inspector_row_applies_or_reverts_alone() {
    use ember_runtime::core::Transform;
    use ember_runtime::core::glam::{EulerRot, Quat, Vec3};
    let mut h = Harness::new();
    let id = h.core.create_entity("Crate", None, None).unwrap();
    h.core
        .create_prefab(id, "prefabs/crate.prefab.ron")
        .unwrap();
    h.core
        .edit("Scale and turn", |w, _| {
            if let Some(mut t) = w.get_mut::<Transform>(id) {
                t.scale = Vec3::splat(2.0);
                t.rotation = Quat::from_rotation_y(1.0);
            }
            Ok(())
        })
        .unwrap();
    h.core.selection.set(Some(id));
    h.ui.prefab.invalidate();
    for _ in 0..3 {
        h.idle();
    }
    let inspector = h.panel(&Tab::Inspector);
    let label = h.find_in("Scale", inspector).expect("scale row");
    h.click_with(label.center(), PointerButton::Secondary);
    h.idle();
    let revert = h
        .find_containing("Revert to prefab")
        .expect("the row's prefab menu");
    h.click(revert.center());
    h.idle();
    let t = *h.core.world.get::<Transform>(id).unwrap();
    assert_eq!(t.scale, Vec3::ONE, "the scale went back");
    assert!(
        (t.rotation.to_euler(EulerRot::YXZ).0 - 1.0).abs() < 1e-4,
        "the instance root's rotation is its placement and stays"
    );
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
    super::assets::refresh(&h.core, &mut h.ui, true);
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
    let src = "export var target: entity\nexport var spare: entity\nexport var maybe: entity\nexport var my_maybe: entity\nfn on_update(dt: float) {\n    target.send(1)\n    if my_maybe.valid() {\n        my_maybe.send(1)\n    }\n    maybe.send(1)\n}\n";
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
        ["maybe".to_string(), "target".to_string()]
            .into_iter()
            .collect(),
        "a field checked with `.valid()` is optional"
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

/// Kenji hides a whole folder of props from its row's eye: everything in it
/// goes (one undo step), the eye says when part of it is hidden, and H on
/// the selected folder does the same.
#[test]
fn a_folders_eye_hides_and_shows_everything_inside() {
    use ember_runtime::core::{Material, MeshRenderer, Primitive};
    let mut h = Harness::new();
    let mut props = Vec::new();
    for i in 0..3 {
        let id = h
            .core
            .create_entity(&format!("Prop {i}"), None, None)
            .unwrap();
        h.core
            .edit("mesh", |w, _| {
                w.insert(
                    id,
                    MeshRenderer::primitive(Primitive::Cube, Material::default()),
                )
                .map_err(|e| crate::core::EditorError::Invalid(e.to_string()))
            })
            .unwrap();
        props.push(id);
    }
    let folder = h.core.create_scene_folder("Props", None, &props).unwrap();
    h.core.selection.clear();
    h.idle();
    h.idle();
    let shown = |h: &Harness| {
        props
            .iter()
            .filter(|&&p| {
                h.core
                    .active_world()
                    .get::<MeshRenderer>(p)
                    .unwrap()
                    .visible
            })
            .count()
    };
    let panel = h.panel(&Tab::Hierarchy);
    let row = h.find_in("Props", panel).expect("folder row");
    // The eye appears on hover at the row's right end.
    h.hover(row.center());
    h.idle();
    let eye_at = |h: &Harness, icon: &str| {
        h.texts()
            .iter()
            .find(|(t, r)| {
                t == icon
                    && (r.center().y - row.center().y).abs() < 6.0
                    && panel.contains(r.center())
            })
            .map(|(_, r)| *r)
    };
    let eye = eye_at(&h, super::icons::EYE).expect("the folder's eye");
    let steps = h.core.history.undo_len();
    h.click(eye.center());
    h.idle();
    assert_eq!(shown(&h), 0, "everything inside is hidden");
    assert_eq!(h.core.history.undo_len(), steps + 1);
    assert!(
        h.core.selection.is_empty(),
        "the eye does not select the row"
    );
    // Hidden, the slashed eye stays without hovering.
    h.hover(panel.center() + egui::vec2(0.0, 200.0));
    h.idle();
    assert!(eye_at(&h, super::icons::EYE_SLASH).is_some());
    // One prop shown again: the folder is partly hidden; a click hides all.
    super::commands::set_visible(&mut h.core, &mut h.ui, &props[..1], true);
    assert_eq!(
        super::commands::subtree_visibility(h.core.active_world(), folder),
        Some((1, 2))
    );
    // H on the selected folder shows it all, then hides it all.
    h.core.selection.set(Some(folder));
    h.ui.focus.scope = Some(Tab::Hierarchy);
    h.idle();
    h.key(Key::H, Modifiers::NONE);
    h.idle();
    assert_eq!(shown(&h), 0, "partly hidden: H hides the rest");
    h.key(Key::H, Modifiers::NONE);
    h.idle();
    assert_eq!(shown(&h), 3);
}

/// Ctrl+G with snapping on puts the group's pivot on the move grid.
#[test]
fn group_selection_puts_the_pivot_on_the_snap_grid() {
    use ember_runtime::core::Transform;
    use ember_runtime::core::glam::Vec3;
    let mut h = Harness::new();
    let ids: Vec<_> = [
        Vec3::ZERO,
        Vec3::new(0.0, 0.0, 0.5),
        Vec3::new(1.0, 0.0, 2.5),
    ]
    .into_iter()
    .enumerate()
    .map(|(i, p)| {
        h.core
            .create_entity(
                &format!("Piece {i}"),
                None,
                Some(Transform::from_translation(p)),
            )
            .unwrap()
    })
    .collect();
    h.core.selection.set_many(ids.clone());
    h.ui.prefs.snap = true;
    h.ui.prefs.snap_translate = 0.5;
    let ctx = h.ctx.clone();
    super::commands::run(
        super::commands::Command::Group,
        &ctx,
        &mut h.core,
        &mut h.ui,
    );
    let g = h.core.selection.primary().unwrap();
    let pivot = h
        .core
        .active_world()
        .get::<Transform>(g)
        .unwrap()
        .translation;
    assert_eq!(
        pivot,
        Vec3::new(0.5, 0.0, 1.0),
        "the centre (1/3, 0, 1) on the 0.5 m grid"
    );
    for id in ids {
        let local = h
            .core
            .active_world()
            .get::<Transform>(id)
            .unwrap()
            .translation;
        assert_eq!(local * 2.0, (local * 2.0).round(), "{local}");
    }
}

#[test]
fn prefab_parts_say_who_owns_them_and_deleted_ones_come_back_from_the_row() {
    use super::icons;
    let mut h = Harness::new();
    let gate = h.core.create_entity("Gate", None, None).unwrap();
    let panel_id = h.core.create_entity("Panel", Some(gate), None).unwrap();
    h.core
        .create_prefab(gate, "prefabs/gate.prefab.ron")
        .unwrap();
    super::hierarchy::set_open(&mut h.ui, gate, true);
    h.idle();
    let panel = h.panel(&Tab::Hierarchy);
    assert!(h.find_in("Panel", panel).is_some());
    // Deleting a prefab part says it is an override and leaves a mark on
    // the row it was under.
    h.core.selection.set(Some(panel_id));
    super::commands::delete_selection(&mut h.core, &mut h.ui);
    h.idle();
    let status =
        h.ui.status
            .as_ref()
            .map(|s| s.0.clone())
            .unwrap_or_default();
    assert!(
        status.contains("from this instance of gate.prefab.ron") && status.contains("override"),
        "{status}"
    );
    assert!(h.find_in("Panel", panel).is_none());
    let gate_row = h.find_in("Gate", panel).expect("gate row");
    let chip = h
        .texts()
        .into_iter()
        .find(|(t, r)| {
            *t == format!("{} 1", icons::MINUS) && (r.center().y - gate_row.center().y).abs() < 6.0
        })
        .map(|(_, r)| r)
        .expect("the deleted-part chip on the Gate row");
    h.click(chip.center());
    h.idle();
    assert!(h.core.world.contains(panel_id), "restored under its old id");
    assert!(h.find_in("Panel", panel).is_some());
    assert_eq!(
        h.core.selection.ids(),
        &[] as &[ember_runtime::core::EntityId],
        "the chip does not select"
    );
    // An object added to the instance carries a "+" on its icon.
    h.core.create_entity("Extra", Some(gate), None).unwrap();
    h.idle();
    let row = h.find_in("Extra", panel).expect("added row");
    assert!(
        h.texts()
            .iter()
            .any(|(t, r)| t == icons::PLUS && (r.center().y - row.center().y).abs() < 8.0),
        "the added mark"
    );
    let panel_row = h.find_in("Panel", panel).expect("part row");
    assert!(
        !h.texts()
            .iter()
            .any(|(t, r)| t == icons::PLUS && (r.center().y - panel_row.center().y).abs() < 4.0),
        "prefab parts have none"
    );
    // Editable Children off: one row, a click on a part picks the instance.
    h.core.selection.set(Some(gate));
    let ctx = h.ctx.clone();
    super::commands::run(
        super::commands::Command::EditableChildren,
        &ctx,
        &mut h.core,
        &mut h.ui,
    );
    h.idle();
    assert!(super::hierarchy::children_locked(&h.core.world, gate));
    assert!(h.find_in("Panel", panel).is_none());
    assert!(h.find_in("Extra", panel).is_none());
    assert!(h.find_in("Gate", panel).is_some());
    assert_eq!(
        crate::core::viewport::pick_target(&h.core.world, panel_id, &[gate]),
        gate
    );
    // Search does not list the parts either.
    h.ui.hierarchy.filter = "Panel".into();
    h.idle();
    let listed = h
        .texts()
        .iter()
        .filter(|(t, r)| t == "Panel" && panel.contains(r.center()))
        .count();
    assert_eq!(listed, 1, "only the search field says Panel");
    h.ui.hierarchy.filter.clear();
    super::commands::run(
        super::commands::Command::EditableChildren,
        &ctx,
        &mut h.core,
        &mut h.ui,
    );
    h.idle();
    assert!(h.find_in("Panel", panel).is_some());
}

#[test]
fn create_pillar_makes_a_parametric_column_sized_in_the_inspector() {
    use ember_runtime::core::{Blockout, BlockoutShape, Transform};
    let mut h = Harness::new();
    for (preset, round) in [("Pillar", false), ("Round Pillar", true)] {
        let id = super::commands::create_preset_at(&mut h.core, &mut h.ui, preset, None, None)
            .expect("created");
        let w = h.core.active_world();
        let b = *w.get::<Blockout>(id).expect("a parametric piece");
        assert!(
            matches!(b.shape, BlockoutShape::Pillar { round: r, height, .. } if r == round && height == 3.0),
            "{b:?}"
        );
        assert_eq!(
            w.get::<Transform>(id).unwrap().scale,
            ember_runtime::core::glam::Vec3::ONE,
            "sized by parameters, not scale (the grid stays 1 m)"
        );
    }
    // The inspector offers the section and the three sizes.
    h.ui.focus_tab(Tab::Inspector);
    for _ in 0..3 {
        h.idle();
    }
    let inspector = h.panel(&Tab::Inspector);
    for label in ["Section", "Width", "Depth", "Height"] {
        assert!(h.find_in(label, inspector).is_some(), "{label}");
    }
    assert!(
        h.find_containing("Round pillar Ø 0.60 m, 3.00 m tall")
            .is_some()
    );
}
