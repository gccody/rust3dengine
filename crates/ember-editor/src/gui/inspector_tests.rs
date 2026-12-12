//! Whole-editor tests of the inspector's fields (see [`super::harness`]):
//! multi-object editing with mixed values, click-to-select-all in number
//! fields, and the scroll position when the selection changes.

use egui::{Key, Modifiers, Pos2, Vec2};
use ember_runtime::core::glam::Vec3;
use ember_runtime::core::{EntityId, FieldValue, MeshRenderer, Script, Transform};

use super::harness::Harness;
use super::state::Tab;

/// A laptop's screen (the inspector is narrow there).
const LAPTOP: Vec2 = Vec2::new(1366.0, 768.0);

/// The number field of axis `axis` ("X", "Y" or "Z") in the inspector row labelled `row`.
fn axis_field(h: &Harness, row: &str, axis: &str) -> Pos2 {
    let inspector = h.panel(&Tab::Inspector);
    let label = h.find_in(row, inspector).expect("the row");
    let badge = h
        .texts()
        .iter()
        .filter(|(t, r)| t == axis && inspector.contains(r.center()))
        .map(|(_, r)| *r)
        .find(|r| (r.center().y - label.center().y).abs() < 6.0)
        .expect("the axis badge");
    Pos2::new(badge.max.x + 20.0, badge.center().y)
}

fn transform(h: &Harness, id: EntityId) -> Transform {
    *h.core.active_world().get::<Transform>(id).unwrap()
}

fn set_scale(h: &mut Harness, id: EntityId, s: Vec3) {
    h.core
        .edit("scale", |w, _| {
            let mut t = w.get::<Transform>(id).map(|t| *t).unwrap_or_default();
            t.scale = s;
            w.insert(id, t)
                .map_err(|e| crate::core::EditorError::Invalid(e.to_string()))
        })
        .unwrap();
}

#[test]
fn a_click_selects_the_whole_number_so_typing_replaces_it() {
    let mut h = Harness::with_screen(LAPTOP);
    let id = h.core.create_entity("Platform", None, None).unwrap();
    set_scale(&mut h, id, Vec3::new(4.0, 0.5, 8.0));
    h.core.selection.set(Some(id));
    h.idle();
    h.idle();
    // No Ctrl+A: the click alone must select all of "4.000".
    h.click(axis_field(&h, "Scale", "X"));
    h.idle();
    h.type_text("8");
    h.key(Key::Enter, Modifiers::NONE);
    h.idle();
    assert_eq!(transform(&h, id).scale, Vec3::new(8.0, 0.5, 8.0));
    // A quick click (press and release in one frame) too.
    h.quick_click(axis_field(&h, "Position", "Y"));
    h.idle();
    h.type_text("2");
    h.key(Key::Enter, Modifiers::NONE);
    h.idle();
    assert_eq!(transform(&h, id).translation.y, 2.0);
}

#[test]
fn float_noise_below_zero_shows_as_zero() {
    let mut h = Harness::with_screen(LAPTOP);
    let id = h
        .core
        .create_entity(
            "Wall",
            None,
            Some(Transform::from_translation(Vec3::new(1.0, -0.000_01, -0.0))),
        )
        .unwrap();
    h.core.selection.set(Some(id));
    h.idle();
    h.idle();
    let inspector = h.panel(&Tab::Inspector);
    let negative_zero: Vec<_> = h
        .texts()
        .iter()
        .filter(|(t, r)| inspector.contains(r.center()) && t.starts_with("-0.0"))
        .collect();
    assert!(negative_zero.is_empty(), "{negative_zero:?}");
    assert!(
        h.texts()
            .iter()
            .any(|(t, r)| inspector.contains(r.center()) && t.starts_with("0.0")),
        "the zero shows"
    );
}

#[test]
fn a_zero_scale_warns() {
    let mut h = Harness::new();
    let id = h.core.create_entity("Flat", None, None).unwrap();
    set_scale(&mut h, id, Vec3::new(1.0, 0.0, 1.0));
    h.core.selection.set(Some(id));
    h.idle();
    h.idle();
    assert!(
        h.find_containing("Scale Y is 0").is_some(),
        "{:?}",
        h.texts_containing("Scale")
    );
}

/// Two doors running the same script, one swinging 110°, the other 90° (the
/// script's default): selected together.
fn two_doors() -> (Harness, EntityId, EntityId) {
    let mut h = Harness::new();
    h.core
        .write_script(
            "scripts/door.spk",
            "export var swing_degrees: float = 90.0\nexport var speed: float = 2.0\nfn on_update(dt: float) {\n}\n",
            false,
        )
        .unwrap();
    let a = h.core.create_entity("Door A", None, None).unwrap();
    let b = h.core.create_entity("Door B", None, None).unwrap();
    let mut wide = Script {
        path: "scripts/door.spk".into(),
        ..Script::default()
    };
    wide.fields
        .insert("swing_degrees".into(), FieldValue::Float(110.0));
    let plain = Script {
        path: "scripts/door.spk".into(),
        ..Script::default()
    };
    h.core.world.insert(a, wide).unwrap();
    h.core.world.insert(b, plain).unwrap();
    h.core
        .world
        .insert(a, Transform::from_translation(Vec3::new(1.0, 2.0, 3.0)))
        .unwrap();
    h.core
        .world
        .insert(b, Transform::from_translation(Vec3::new(5.0, 2.0, 3.0)))
        .unwrap();
    h.core.selection.set_many([a, b]);
    h.idle();
    h.idle();
    (h, a, b)
}

fn swing(h: &Harness, id: EntityId) -> Option<f64> {
    let s = h.core.active_world().get::<Script>(id).unwrap().clone();
    match s.fields.get("swing_degrees") {
        Some(FieldValue::Float(f)) => Some(*f),
        None => None,
        other => panic!("{other:?}"),
    }
}

/// The value field of the inspector row labelled `row` (its painted text).
fn value_field(h: &Harness, row: &str) -> Pos2 {
    let inspector = h.panel(&Tab::Inspector);
    let label = h.find_in(row, inspector).expect("the row");
    h.texts()
        .iter()
        .filter(|(t, r)| {
            t != row
                && inspector.contains(r.center())
                && r.min.x > label.max.x
                && (r.center().y - label.center().y).abs() < 6.0
        })
        .map(|(_, r)| r.center())
        .next()
        .expect("the row's value")
}

#[test]
fn mixed_values_show_a_dash_and_only_set_fields_are_written() {
    let (mut h, a, b) = two_doors();
    let inspector = h.panel(&Tab::Inspector);
    let row = h.find_in("Swing degrees", inspector).expect("swing row");
    let dash = h
        .texts()
        .iter()
        .find(|(t, r)| t == "—" && (r.center().y - row.center().y).abs() < 6.0)
        .map(|(_, r)| *r);
    assert!(dash.is_some(), "the differing field shows a dash");
    // Speed is the same on both: it shows its value.
    let speed = h.find_in("Speed", inspector).unwrap();
    assert!(
        h.texts()
            .iter()
            .any(|(t, r)| t.starts_with("2.0") && (r.center().y - speed.center().y).abs() < 6.0)
    );
    // Position X differs, Y and Z do not.
    let px = axis_field(&h, "Position", "X");
    assert!(
        h.texts()
            .iter()
            .any(|(t, r)| t == "—" && (r.center().y - px.y).abs() < 6.0 && r.min.x < px.x + 40.0)
    );

    // Editing another field leaves the differing swing alone.
    h.click(value_field(&h, "Speed"));
    h.idle();
    h.type_text("3");
    h.key(Key::Enter, Modifiers::NONE);
    h.idle();
    assert_eq!(swing(&h, a), Some(110.0));
    assert_eq!(swing(&h, b), None, "B still uses the default");
    for id in [a, b] {
        let s = h.core.active_world().get::<Script>(id).unwrap().clone();
        assert_eq!(s.fields.get("speed"), Some(&FieldValue::Float(3.0)));
    }
    // A typed 0.6 is stored as 0.6, not as the f32 widget's
    // 0.6000000238418579 (which would end up in the scene file).
    h.click(value_field(&h, "Speed"));
    h.idle();
    h.type_text("0.6");
    h.key(Key::Enter, Modifiers::NONE);
    h.idle();
    let speed = h
        .core
        .active_world()
        .get::<Script>(a)
        .unwrap()
        .fields
        .get("speed")
        .cloned();
    assert_eq!(speed, Some(FieldValue::Float(0.6)));

    // Typing the primary's own value into the dash sets it on both.
    let primary = h.core.selection.primary().unwrap();
    assert_eq!(primary, b, "the last selected is the primary");
    h.click(value_field(&h, "Swing degrees"));
    h.idle();
    h.type_text("90");
    h.key(Key::Enter, Modifiers::NONE);
    h.idle();
    assert_eq!(swing(&h, a), Some(90.0));
    assert_eq!(swing(&h, b), Some(90.0));
    // Now they agree: no dash any more.
    let row = h.find_in("Swing degrees", inspector).unwrap();
    assert!(
        !h.texts()
            .iter()
            .any(|(t, r)| t == "—" && (r.center().y - row.center().y).abs() < 6.0)
    );
}

#[test]
fn a_typed_mixed_axis_sets_that_axis_and_keeps_the_others() {
    let (mut h, a, b) = two_doors();
    h.click(axis_field(&h, "Position", "X"));
    h.idle();
    h.type_text("7");
    h.key(Key::Enter, Modifiers::NONE);
    h.idle();
    assert_eq!(transform(&h, a).translation, Vec3::new(7.0, 2.0, 3.0));
    assert_eq!(transform(&h, b).translation, Vec3::new(7.0, 2.0, 3.0));
    // Tabbing through a mixed field without typing changes nothing.
    h.core
        .world
        .insert(a, Transform::from_translation(Vec3::new(1.0, 2.0, 3.0)))
        .unwrap();
    h.idle();
    h.click(axis_field(&h, "Position", "X"));
    h.idle();
    h.key(Key::Tab, Modifiers::NONE);
    h.key(Key::Enter, Modifiers::NONE);
    h.idle();
    assert_eq!(transform(&h, a).translation.x, 1.0);
    assert_eq!(transform(&h, b).translation.x, 7.0);
}

#[test]
fn a_new_selection_starts_the_inspector_at_the_top() {
    let mut h = Harness::with_screen(LAPTOP);
    let a = h.core.create_entity("Long", None, None).unwrap();
    let b = h.core.create_entity("Other", None, None).unwrap();
    // Enough components to scroll, on both.
    for id in [a, b] {
        for kind in [
            "rigid_body",
            "collider",
            "audio_source",
            "point_light",
            "camera",
        ] {
            let k = ember_runtime::core::ComponentKind::from_name(kind).unwrap();
            h.core
                .world
                .set_component_json(id, k, ember_runtime::core::World::default_component_json(k))
                .unwrap();
        }
    }
    h.core.selection.set(Some(a));
    h.idle();
    h.idle();
    let inspector = h.panel(&Tab::Inspector);
    let top = h
        .find_in("Position", inspector)
        .expect("Transform at the top");
    // Scroll down.
    h.hover(inspector.center());
    for _ in 0..8 {
        h.frame(vec![egui::Event::MouseWheel {
            unit: egui::MouseWheelUnit::Point,
            delta: egui::vec2(0.0, -200.0),
            phase: egui::TouchPhase::Move,
            source: egui::MouseWheelSource::Wheel,
            modifiers: Modifiers::NONE,
        }]);
    }
    // Let the smooth scrolling finish.
    for _ in 0..60 {
        h.idle();
    }
    let scrolled = h.find_in("Position", inspector);
    assert!(
        scrolled.is_none_or(|r| r.min.y < top.min.y - 50.0),
        "scrolled down"
    );
    h.core.selection.set(Some(b));
    h.idle();
    h.idle();
    let pos = h
        .find_in("Position", inspector)
        .expect("B's Transform in view");
    assert!((pos.min.y - top.min.y).abs() < 2.0, "{pos:?} vs {top:?}");
    // Back to A: where it was.
    h.core.selection.set(Some(a));
    h.idle();
    h.idle();
    let back = h.find_in("Position", inspector);
    assert!(back.is_none_or(|r| r.min.y < top.min.y - 50.0), "{back:?}");
}

#[test]
fn an_override_appearing_does_not_move_the_fields_and_its_badge_is_whole() {
    let mut h = Harness::with_screen(LAPTOP);
    h.core
        .write_script(
            "scripts/door.spk",
            "export var swing_degrees: float = 90.0\nexport var slide_height: float = 0.0\nexport var open_time: float = 1.0\nexport var close_after: float = 3.0\nfn on_update(dt: float) {\n}\n",
            false,
        )
        .unwrap();
    let door = h.core.create_entity("Door", None, None).unwrap();
    h.core
        .world
        .insert(
            door,
            Script {
                path: "scripts/door.spk".into(),
                ..Script::default()
            },
        )
        .unwrap();
    let path = h
        .core
        .create_prefab(door, "prefabs/door.prefab.ron")
        .unwrap();
    let id = h.core.instantiate_prefab(&path, None, None).unwrap();
    h.core.selection.set(Some(id));
    h.idle();
    h.idle();
    let inspector = h.panel(&Tab::Inspector);
    let before = h.find_in("Open time", inspector).expect("the row");
    assert!(h.find_containing("overridden").is_none());
    // Change three fields (as a drag would, one undo step).
    h.core.begin_edit("Fields");
    {
        let mut s = h.core.world.get_mut::<Script>(id).unwrap();
        s.fields
            .insert("swing_degrees".into(), FieldValue::Float(110.0));
        s.fields
            .insert("slide_height".into(), FieldValue::Float(1.0));
        s.fields
            .insert("close_after".into(), FieldValue::Float(5.0));
    }
    h.core.end_edit();
    h.ui.prefab.invalidate();
    h.idle();
    h.idle();
    let after = h.find_in("Open time", inspector).expect("the row");
    assert_eq!(before.min.y, after.min.y, "the fields stay where they were");
    // On a laptop the chip is the prefab icon and the count (its words
    // would run over the card's title); the tooltip names the fields.
    let badge = h
        .texts()
        .iter()
        .find(|(t, r)| {
            t.starts_with(super::icons::PACKAGE)
                && t.contains('3')
                && inspector.contains(r.center())
        })
        .map(|(_, r)| *r)
        .expect("the badge says how many");
    assert!(
        inspector.contains(badge.max),
        "never cut off: {badge:?} in {inspector:?}"
    );
    let title = h
        .texts()
        .iter()
        .find(|(t, r)| t.ends_with("Script") && (r.center().y - badge.center().y).abs() < 6.0)
        .map(|(_, r)| *r)
        .expect("the Script title");
    assert!(badge.min.x > title.max.x, "{badge:?} over {title:?}");
    let (_, tip) = super::prefab_ui::override_badge_text(
        id,
        ember_runtime::core::ComponentKind::Script,
        &h.core.prefab_visible_overrides(id).unwrap(),
    )
    .unwrap();
    for name in ["Swing degrees", "Slide height", "Close after"] {
        assert!(tip.contains(name), "{tip}");
    }
}

#[test]
fn tab_walks_the_transform_fields_in_reading_order() {
    let mut h = Harness::with_screen(LAPTOP);
    let id = h.core.create_entity("Crate", None, None).unwrap();
    h.core.selection.set(Some(id));
    h.idle();
    h.idle();
    h.click(axis_field(&h, "Position", "X"));
    h.idle();
    // Type 1..9 into the nine fields, Tab between them.
    for n in 1..=9 {
        h.type_text(&n.to_string());
        h.key(Key::Tab, Modifiers::NONE);
        h.idle();
    }
    h.idle();
    let t = transform(&h, id);
    assert_eq!(t.translation, Vec3::new(1.0, 2.0, 3.0), "position X, Y, Z");
    let (x, y, z) = t.rotation.to_euler(glam::EulerRot::YXZ);
    let deg = |r: f32| (r.to_degrees() * 10.0).round() / 10.0;
    assert_eq!(
        (deg(y), deg(x), deg(z)),
        (4.0, 5.0, 6.0),
        "then rotation X, Y, Z"
    );
    assert_eq!(t.scale, Vec3::new(7.0, 8.0, 9.0), "then scale X, Y, Z");
}

#[test]
fn a_prefab_part_fits_a_laptop_inspector() {
    let mut h = Harness::with_screen(LAPTOP);
    let pair = h
        .core
        .create_entity("Crate Pair With A Long Name", None, None)
        .unwrap();
    h.core.create_entity("Crate", Some(pair), None).unwrap();
    let path = h
        .core
        .create_prefab(pair, "prefabs/crate_pair_with_a_long_name.prefab.ron")
        .unwrap();
    let root = h.core.instantiate_prefab(&path, None, None).unwrap();
    let part = h.core.world.children(root)[0];
    h.core.begin_edit("Scale");
    h.core.world.get_mut::<Transform>(part).unwrap().scale = Vec3::splat(2.0);
    h.core.end_edit();
    h.ui.prefab.invalidate();
    h.core.selection.set(Some(part));
    h.idle();
    h.idle();
    let inspector = h.panel(&Tab::Inspector);
    // The banner offers the way to the instance root without widening
    // the inspector: every field stays inside it, nothing scrolls sideways.
    assert!(
        h.find_containing("Crate Pair With A Long Name").is_some(),
        "{:?}",
        h.texts()
    );
    let scale = h.find_in("Scale", inspector).expect("the scale row");
    let rightmost = h
        .texts()
        .iter()
        .filter(|(t, r)| t.starts_with("2.0") && (r.center().y - scale.center().y).abs() < 6.0)
        .map(|(_, r)| r.max.x)
        .fold(f32::MIN, f32::max);
    assert!(rightmost > inspector.min.x, "the scale values are shown");
    assert!(
        rightmost <= inspector.max.x,
        "scale Z ends at {rightmost}, the inspector at {}",
        inspector.max.x
    );
    for button in ["Apply all", "Revert all"] {
        let r = h.find_in(button, inspector).expect(button);
        assert!(
            r.max.x <= inspector.max.x,
            "{button} at {r:?} in {inspector:?}"
        );
    }
    // The Transform card's override chip does not run over its title.
    let title = h
        .texts()
        .iter()
        .find(|(t, r)| t.ends_with("Transform") && inspector.contains(r.center()))
        .map(|(_, r)| *r)
        .expect("the Transform title");
    let chip = h
        .texts()
        .iter()
        .find(|(t, r)| {
            t.starts_with(super::icons::PACKAGE) && (r.center().y - title.center().y).abs() < 6.0
        })
        .map(|(_, r)| *r)
        .expect("the override chip");
    assert!(
        chip.min.x >= title.max.x,
        "chip {chip:?} overlaps the title {title:?}"
    );
}

/// An entity carrying every component the inspector can show, selected in a
/// laptop-wide editor that is tall enough to show the whole inspector, with every
/// collapsible section of every card opened. With `model` its mesh is a part of an
/// imported model (material slots, the model's materials), else a primitive with
/// inline material values.
fn everything_open(width: f32, model: bool) -> (Harness, EntityId) {
    let mut h = Harness::with_screen(Vec2::new(width, 14_000.0));
    h.ui.layout_auto = true;
    // A rigged, animated model in a deep folder: long asset paths once pushed the
    // whole inspector wider than its panel.
    let model_path =
        "assets/models/characters/heroes/imported_from_dcc/rigged_arm_with_a_long_name.glb";
    let file = h.core.project_dir.join(model_path);
    std::fs::create_dir_all(file.parent().unwrap()).unwrap();
    std::fs::copy(
        concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../projects/sandbox/assets/models/rigged_arm.glb"
        ),
        &file,
    )
    .unwrap();
    let id = h.core.import_model(model_path, None, None).unwrap();
    let world = h.core.active_world();
    let mesh: MeshRenderer = world
        .descendants(id)
        .into_iter()
        .find_map(|e| world.get::<MeshRenderer>(e).map(|m| (*m).clone()))
        .expect("a mesh in the model");
    h.core
        .edit("add all", |w, _| {
            for &kind in ember_runtime::core::ComponentKind::ALL {
                // A prefab link makes the entity read-only; some kinds exclude
                // others; whatever can be added is.
                if kind.name().contains("prefab") {
                    continue;
                }
                let _ = w.add_default_component(id, kind);
            }
            if model {
                let _ = w.insert(id, mesh);
            }
            Ok(())
        })
        .unwrap();
    h.core.selection.set(Some(id));
    h.track_sections();
    h.idle();
    // Open every collapsed section (opening one can reveal more inside it).
    for _ in 0..400 {
        let inspector = h.panel(&Tab::Inspector);
        let Some((_, rect)) = h
            .collapsed_sections()
            .iter()
            .find(|(_, r)| inspector.contains(r.center()))
            .cloned()
        else {
            break;
        };
        h.click(rect.center());
        h.idle();
        h.idle();
    }
    (h, id)
}

/// Two sections sharing an id (a material's and a collider's "Layers" headers
/// once did) make egui paint a red "First use of widget ID" warning over the
/// inspector: no section of any component may clash with another.
#[test]
fn no_inspector_section_clashes_with_another() {
    for model in [false, true] {
        let (h, _) = everything_open(1366.0, model);
        let clashes = h.texts_containing("use of ");
        assert!(
            clashes.is_empty(),
            "model {model}: egui id clashes: {clashes:?}"
        );
        // Every section was opened (or the clash could hide in a closed one).
        let inspector = h.panel(&Tab::Inspector);
        let closed: Vec<_> = h
            .collapsed_sections()
            .iter()
            .filter(|(_, r)| inspector.contains(r.center()))
            .collect();
        assert!(
            closed.is_empty(),
            "model {model}: still collapsed: {closed:?}"
        );
        assert!(h.find_containing("Clearcoat, sheen and specular").is_some() || model);
    }
}

/// At a laptop's 1366 points the inspector column is about 320 points wide:
/// every row of every section fits it, none is cut off at the right edge.
#[test]
fn every_inspector_section_fits_a_laptop_column() {
    for model in [true, false] {
        fits_the_column(model);
    }
}

fn fits_the_column(model: bool) {
    let (h, _) = everything_open(1366.0, model);
    let inspector = h.panel(&Tab::Inspector);
    assert!(inspector.width() <= 340.0, "{inspector:?}");
    // Text a field clips to itself (a long name in a text box) is fine; text the
    // panel's edge cuts off is not.
    let cut: Vec<_> = h
        .texts_with_clip()
        .filter(|(_, r, clip)| {
            inspector.contains(r.left_center())
                // A glyph's ink may reach a point or two past its layout box.
                && r.max.x > inspector.max.x + 2.5
                && clip.max.x >= inspector.max.x - 16.0
        })
        .map(|(t, r, _)| {
            let row: Vec<&str> = h
                .texts()
                .iter()
                .filter(|(_, o)| (o.center().y - r.center().y).abs() < 6.0 && o.min.x < r.min.x)
                .map(|(o, _)| o.as_str())
                .collect();
            format!("{row:?} {t:?} ends at {:.0}", r.max.x)
        })
        .collect();
    assert!(
        cut.is_empty(),
        "model {model}, inspector {:.0}..{:.0}: {cut:#?}",
        inspector.min.x,
        inspector.max.x
    );
}

#[test]
fn the_simple_view_hides_advanced_rows_until_they_are_set() {
    use ember_runtime::core::{Camera, Material, Primitive};
    // Tall, so every card of the inspector is on screen.
    let mut h = Harness::with_screen(Vec2::new(1600.0, 2400.0));
    let id = h.core.create_entity("Cube", None, None).unwrap();
    h.core
        .edit("setup", |w, _| {
            w.insert(
                id,
                MeshRenderer::primitive(Primitive::Cube, Material::default()),
            )
            .unwrap();
            w.insert(id, Camera::default()).unwrap();
            Ok(())
        })
        .unwrap();
    h.core.selection.set(Some(id));
    h.idle();
    h.idle();
    let inspector = h.panel(&Tab::Inspector);
    // Long labels are cut short with an ellipsis: match their start.
    let has = |h: &Harness, label: &str| {
        h.texts()
            .iter()
            .any(|(t, r)| t.starts_with(label) && inspector.contains(r.center()))
    };
    for label in ["Decal layers", "Double-sided", "Primary", "Base color"] {
        assert!(has(&h, label), "full view: {label}");
    }
    assert!(h.find_containing("advanced settings hidden").is_none());

    // The header's toggle switches to the Simple view (and is remembered).
    let toggle = h
        .find_in("\u{E434}  Simple", inspector)
        .expect("the Simple toggle");
    h.click(toggle.center());
    h.idle();
    h.idle();
    assert!(h.ui.prefs.inspector_simple);
    assert!(h.ui.prefs_dirty);
    for label in ["Decal layers", "Double-sided", "Primary", "Base color"] {
        assert!(!has(&h, label), "simple view: {label}");
    }
    for label in ["Main camera", "Colour", "Cast shadows", "Roughness"] {
        assert!(
            h.find_in(label, inspector).is_some(),
            "simple view: {label}"
        );
    }
    assert!(
        h.find_containing("advanced settings hidden").is_some(),
        "{:?}",
        h.texts_containing("Simple")
    );

    // A value someone set is never hidden.
    h.core
        .edit("layers", |w, _| {
            w.get_mut::<MeshRenderer>(id).unwrap().decal_layers = 0;
            Ok(())
        })
        .unwrap();
    h.idle();
    assert!(has(&h, "Decal layers"));
    assert!(!has(&h, "Double-sided"));

    // "Show all" goes back to the full view.
    let all = h.find_in("Show all", inspector).expect("Show all");
    h.click(all.center());
    h.idle();
    h.idle();
    assert!(!h.ui.prefs.inspector_simple);
    assert!(has(&h, "Double-sided"));
    assert!(has(&h, "Primary"));
}

#[test]
fn long_names_read_whole_in_the_inspector_header_on_a_laptop() {
    let mut h = Harness::with_screen(LAPTOP);
    for name in ["Deck High (2)", "Moving Platform", "Divider Door Wall"] {
        let id = h.core.create_entity(name, None, None).unwrap();
        h.core.selection.set(Some(id));
        h.idle();
        h.idle();
        let inspector = h.panel(&Tab::Inspector);
        let (_, text, clip) = h
            .texts_with_clip()
            .find(|(t, r, _)| *t == name && inspector.contains(r.center()))
            .unwrap_or_else(|| panic!("{name} in the header"));
        assert!(
            clip.contains_rect(text),
            "{name} is cut off: text {text:?}, field {clip:?}"
        );
        // The header fits the panel: it never widens the inspector (which
        // would push every field right of where the panel shows it). The
        // toggle's icon ends inside the panel's margin (6), the header's
        // (8), the button's padding and the row's spacing.
        let (_, toggle) = h
            .texts()
            .iter()
            .find(|(t, r)| {
                t == super::icons::SLIDERS_HORIZONTAL
                    && (r.center().y - text.center().y).abs() < 12.0
            })
            .expect("the Simple toggle beside the name");
        assert!(
            toggle.max.x <= inspector.max.x - 26.0,
            "the header overflows: toggle {toggle:?} in {inspector:?}"
        );
    }
}

/// Lena drags a script from Assets onto the inspector of two selected
/// crates: the panel lights up and says what the drop does, and both crates
/// get the script in one undo step.
#[test]
fn a_script_dropped_on_the_inspector_goes_onto_every_selected_object() {
    let mut h = Harness::with_screen(LAPTOP);
    h.core
        .write_script("scripts/spin.spk", "fn on_update(dt: float) {\n}\n", false)
        .unwrap();
    let a = h.core.create_entity("Crate A", None, None).unwrap();
    let b = h.core.create_entity("Crate B", None, None).unwrap();
    h.core.selection.set_many([a, b]);
    h.idle();
    h.idle();
    let inspector = h.panel(&Tab::Inspector);
    // Empty space near the bottom of the panel, below the cards.
    let spot = Pos2::new(inspector.center().x, inspector.max.y - 60.0);
    let undo_before = h.core.history.undo_len();
    h.ui.dragging_asset = Some("scripts/spin.spk".into());
    h.hover(spot);
    h.idle();
    assert!(
        h.find_containing("Add the script spin.spk to 2 objects")
            .is_some(),
        "the drop says what it does"
    );
    h.release_at(spot, egui::PointerButton::Primary);
    h.idle();
    for id in [a, b] {
        let s = h
            .core
            .active_world()
            .get::<Script>(id)
            .map(|s| (*s).clone());
        assert_eq!(
            s.map(|s| s.path).as_deref(),
            Some("scripts/spin.spk"),
            "{id:?}"
        );
    }
    assert_eq!(h.core.history.undo_len(), undo_before + 1, "one undo step");
    assert_eq!(
        h.core.selection.ids(),
        &[a, b],
        "the selection stays as it was"
    );
    h.core.undo().unwrap();
    for id in [a, b] {
        assert!(!h.core.active_world().has::<Script>(id), "{id:?}");
    }

    // Something the panel cannot take (an image) shows nothing and does
    // nothing.
    h.ui.dragging_asset = Some("art/grunt.png".into());
    h.hover(spot);
    h.idle();
    assert!(h.find_containing("to 2 objects").is_none());
    h.release_at(spot, egui::PointerButton::Primary);
    h.idle();
    assert!(!h.core.active_world().has::<Script>(a));
}

#[test]
fn a_scaled_plates_collider_is_sized_in_metres() {
    use ember_runtime::core::{Collider, ColliderShape};
    let mut h = Harness::with_screen(LAPTOP);
    let id = h.core.create_entity("Plate", None, None).unwrap();
    set_scale(&mut h, id, Vec3::new(1.0, 0.1, 1.0));
    h.core
        .edit("collider", |w, _| {
            w.insert(id, Collider::default())
                .map_err(|e| crate::core::EditorError::Invalid(e.to_string()))
        })
        .unwrap();
    h.core.selection.set(Some(id));
    h.idle();
    h.idle();
    let inspector = h.panel(&Tab::Inspector);
    assert!(
        h.find_in("World size", inspector).is_some(),
        "the World row"
    );
    assert!(h.find_containing("scaled 1 × 0.1 × 1").is_some());
    // 0.5 m tall in the world: 5 of the plate's own units.
    h.click(axis_field(&h, "World size", "Y"));
    h.idle();
    h.type_text("0.5");
    h.key(Key::Enter, Modifiers::NONE);
    h.idle();
    let ColliderShape::Box { half_extents } =
        h.core.active_world().get::<Collider>(id).unwrap().shape
    else {
        panic!("a box")
    };
    assert!(
        (half_extents * 2.0).abs_diff_eq(Vec3::new(1.0, 5.0, 1.0), 1e-4),
        "{half_extents}"
    );
    // One undo step puts it back.
    h.core.undo().unwrap();
    assert_eq!(
        h.core.active_world().get::<Collider>(id).unwrap().shape,
        Collider::default().shape
    );
    // Unscaled: no World rows.
    set_scale(&mut h, id, Vec3::ONE);
    h.idle();
    h.idle();
    assert!(h.find_in("World size", h.panel(&Tab::Inspector)).is_none());
}

/// Two instances of a plate-and-gate prefab: the plate's `pressed` signal
/// opens its own instance's gate.
fn two_plate_gates() -> (Harness, [EntityId; 2], [EntityId; 2]) {
    let mut h = Harness::with_screen(LAPTOP);
    h.core
        .write_script(
            "scripts/plate.spk",
            "signal pressed()\nfn on_update(dt: float) {\n}\n",
            false,
        )
        .unwrap();
    h.core
        .write_script(
            "scripts/gate.spk",
            "pub fn open() {\n}\nfn on_update(dt: float) {\n}\n",
            false,
        )
        .unwrap();
    let pair = h.core.create_entity("PlateGate", None, None).unwrap();
    let plate = h.core.create_entity("Plate", Some(pair), None).unwrap();
    let gate = h.core.create_entity("Gate", Some(pair), None).unwrap();
    h.core
        .world
        .insert(
            gate,
            Script {
                path: "scripts/gate.spk".into(),
                ..Script::default()
            },
        )
        .unwrap();
    h.core
        .world
        .insert(
            plate,
            Script {
                path: "scripts/plate.spk".into(),
                connections: vec![ember_runtime::core::SignalConnection {
                    signal: "pressed".into(),
                    target: gate,
                    script: String::new(),
                    function: "open".into(),
                    args: Vec::new(),
                }],
                ..Script::default()
            },
        )
        .unwrap();
    let path = h
        .core
        .create_prefab(pair, "prefabs/plate_gate.prefab.ron")
        .unwrap();
    h.core.delete_entities(&[pair]).unwrap();
    let a = h
        .core
        .instantiate_prefab_named(&path, None, None, true)
        .unwrap();
    let b = h
        .core
        .instantiate_prefab_named(&path, None, None, true)
        .unwrap();
    let parts = |h: &Harness, root: EntityId| {
        let kids = h.core.world.children(root);
        let find = |n: &str| *kids.iter().find(|&&k| h.core.world.name(k) == n).expect(n);
        (find("Plate"), find("Gate"))
    };
    let (pa, _) = parts(&h, a);
    let (pb, _) = parts(&h, b);
    (h, [a, b], [pa, pb])
}

#[test]
fn several_prefab_instances_show_their_overrides_and_apply_together() {
    let (mut h, [a, b], _) = two_plate_gates();
    // The first instance is moved (an override of its root), the second
    // is as in the prefab.
    h.core.begin_edit("Move");
    h.core.world.get_mut::<Transform>(a).unwrap().translation = Vec3::new(3.0, 0.0, 0.0);
    h.core.end_edit();
    h.core.begin_edit("Scale");
    let kid = h.core.world.children(a)[0];
    h.core.world.get_mut::<Transform>(kid).unwrap().scale = Vec3::splat(2.0);
    h.core.end_edit();
    h.ui.prefab.invalidate();
    // Select both, the one without overrides first.
    h.core.selection.set_many([b, a]);
    h.idle();
    h.idle();
    let inspector = h.panel(&Tab::Inspector);
    assert!(
        h.find_containing("2 instances · 1 with overrides")
            .is_some(),
        "{:?}",
        h.texts_containing("instances")
    );
    // Revert all covers both instances, as one undo step.
    let undo = h.core.history.undo_len();
    h.click(h.find_in("Revert all", inspector).unwrap().center());
    h.idle();
    h.idle();
    assert_eq!(h.core.history.undo_len(), undo + 1, "one undo step");
    assert_eq!(
        h.core.world.get::<Transform>(kid).unwrap().scale,
        Vec3::ONE,
        "the other instance's override was reverted"
    );
    h.ui.prefab.invalidate();
    h.idle();
    assert!(h.find_containing("2 instances · no overrides").is_some());
    h.core.undo().unwrap();
    assert_eq!(
        h.core.world.get::<Transform>(kid).unwrap().scale,
        Vec3::splat(2.0)
    );
}

#[test]
fn several_prefab_instances_apply_in_one_undo_step() {
    let (mut h, [a, b], _) = two_plate_gates();
    for (root, s) in [(a, 2.0), (b, 3.0)] {
        h.core.begin_edit("Scale");
        let kid = h.core.world.children(root)[0];
        h.core.world.get_mut::<Transform>(kid).unwrap().scale = Vec3::splat(s);
        h.core.end_edit();
    }
    h.ui.prefab.invalidate();
    h.core.selection.set_many([a, b]);
    h.idle();
    h.idle();
    assert!(
        h.find_containing("2 instances · all with overrides")
            .is_some()
    );
    let prefab =
        std::fs::read_to_string(h.core.project_dir.join("prefabs/plate_gate.prefab.ron")).unwrap();
    let undo = h.core.history.undo_len();
    let inspector = h.panel(&Tab::Inspector);
    h.click(h.find_in("Apply all", inspector).unwrap().center());
    h.idle();
    assert_eq!(h.core.history.undo_len(), undo + 1, "one undo step");
    let applied =
        std::fs::read_to_string(h.core.project_dir.join("prefabs/plate_gate.prefab.ron")).unwrap();
    assert_ne!(applied, prefab, "the prefab file took the overrides");
    // Undo puts the prefab file back as it was.
    h.core.undo().unwrap();
    let back =
        std::fs::read_to_string(h.core.project_dir.join("prefabs/plate_gate.prefab.ron")).unwrap();
    assert_eq!(back, prefab);
}

#[test]
fn plates_wired_to_their_own_gates_show_each_connection() {
    let (mut h, _, [pa, pb]) = two_plate_gates();
    h.core.selection.set_many([pb, pa]);
    h.idle();
    h.idle();
    let inspector = h.panel(&Tab::Inspector);
    assert!(
        h.find_containing("selected objects are connected differently")
            .is_some(),
        "{:?}",
        h.texts_containing("connect")
    );
    // Each plate's own gate is named, with which plate it belongs to.
    let rows = h.texts_containing(".open()");
    assert_eq!(rows.len(), 2, "{rows:?}");
    assert!(rows.iter().any(|r| r.contains("PlateGate (2)")), "{rows:?}");
    // Nothing editable pretends they share the primary's target.
    let connect = |h: &Harness| {
        let inspector = h.panel(&Tab::Inspector);
        h.texts()
            .iter()
            .any(|(t, r)| t.ends_with("  Connect") && inspector.contains(r.center()))
    };
    assert!(!connect(&h));
    // Clicking an object's name selects it to edit its connections.
    let name = h
        .texts()
        .iter()
        .find(|(t, r)| t.ends_with("/ Plate") && inspector.contains(r.center()))
        .map(|(_, r)| *r)
        .expect("an object button");
    h.click(name.center());
    h.idle();
    assert_eq!(h.core.selection.len(), 1);
    // Wired alike: the ordinary editable Events.
    let world = h.core.active_world();
    let target = world.get::<Script>(pa).unwrap().connections[0].target;
    h.core.world.get_mut::<Script>(pb).unwrap().connections[0].target = target;
    h.core.selection.set_many([pa, pb]);
    h.idle();
    h.idle();
    assert!(h.find_containing("connected differently").is_none());
    assert!(connect(&h), "the ordinary editable Events");
}

/// Two cars of one model file, both authored at the origin (like vehicles.glb).
fn stacked_kit_glb() -> Vec<u8> {
    use ember_runtime::renderer::MeshData;
    use ember_runtime::renderer::glb::{GlbBuilder, GlbNode, PrimitiveAttributes};
    let mut b = GlbBuilder::new();
    let body = MeshData::cuboid(Vec3::new(1.8, 1.4, 4.2));
    let mut roots = Vec::new();
    for name in ["TruckCab", "Minivan"] {
        let mesh = b.add_mesh(name, &[(&body, None, PrimitiveAttributes::default())]);
        roots.push(b.add_node(GlbNode {
            name: name.into(),
            mesh: Some(mesh),
            translation: [0.0, 0.7, 0.0],
            ..GlbNode::default()
        }));
    }
    b.set_scene_roots(roots);
    b.to_glb().unwrap()
}

/// Review item (vehicles.glb): a placed kit whose parts stand stacked says so on its
/// inspector, and Spread apart lines them up, after which the notice goes away.
#[test]
fn a_stacked_kit_says_so_and_spreads_apart() {
    let mut h = Harness::new();
    h.core
        .write_asset_bytes("models/vehicles.glb", &stacked_kit_glb())
        .unwrap();
    let root = h
        .core
        .import_model("models/vehicles.glb", None, None)
        .unwrap();
    h.core.selection.set(Some(root));
    h.idle();
    h.idle();
    let notice = h
        .find_containing("2 separate models")
        .unwrap_or_else(|| panic!("{:?}", h.texts_containing("vehicles")));
    let inspector = h.panel(&Tab::Inspector);
    assert!(inspector.contains(notice.center()));
    // A part on its own is not the kit.
    let part = h.core.active_world().children(root)[0];
    h.core.selection.set(Some(part));
    h.idle();
    h.idle();
    assert!(h.find_containing("2 separate models").is_none());
    h.core.selection.set(Some(root));
    h.idle();
    h.idle();
    let spread = h.find_containing("Spread apart").unwrap();
    h.click(spread.center());
    h.idle();
    h.idle();
    let w = h.core.active_world();
    let xs: Vec<f32> = w
        .children(root)
        .iter()
        .map(|&e| w.get::<Transform>(e).unwrap().translation.x)
        .collect();
    assert!(xs[1] - xs[0] > 1.8, "{xs:?}");
    assert!(
        h.find_containing("2 separate models").is_none(),
        "spread apart, the notice goes"
    );
    assert_eq!(
        h.core.history.undo_label(),
        Some("Spread apart model parts")
    );
}

/// Review item: a script that does not compile says so on the object using it, with its
/// first error and a button that opens the script there, and the console lists the error
/// (and drops it once the script is fixed).
#[test]
fn a_script_with_compile_errors_says_so_in_the_inspector_and_the_console() {
    let mut h = Harness::new();
    let broken = "export var speed: float = 1.0\nfn on_update(dt: float) {\n    let v: float = sped * dt\n}\n";
    h.core
        .write_script("scripts/wander.spk", broken, true)
        .unwrap();
    let id = h.core.create_entity("Fox", None, None).unwrap();
    h.core.add_script(id, "scripts/wander.spk").unwrap();
    h.core.log.retain(|_| false);
    h.core.selection.set(Some(id));
    h.idle();
    h.idle();
    assert!(
        h.find_containing("wander.spk has an error and does not run")
            .is_some(),
        "{:?}",
        h.texts_containing("wander")
    );
    assert!(
        h.find_containing("Line 3:").is_some(),
        "{:?}",
        h.texts_containing("Line")
    );
    assert!(h.find_containing("Declare `export var").is_none());
    // The console lists it.
    h.core.tick(0.0);
    assert_eq!(
        h.core.log.error_count(),
        1,
        "{:?}",
        h.core.log.entries().collect::<Vec<_>>()
    );
    let entry = h.core.log.entries().last().unwrap().clone();
    assert_eq!(entry.source, "scripts/wander.spk");
    assert!(entry.message.contains("sped"), "{}", entry.message);
    // Open at the error.
    let open = h.find_containing("Open at line 3").unwrap();
    h.click(open.center());
    assert_eq!(
        h.ui.scripts["scripts/wander.spk"].goto.map(|g| g.0),
        Some(3),
        "the editor goes to the error's line"
    );
    h.idle();
    // Fixed: the banner and the console entry go.
    h.core
        .write_script("scripts/wander.spk", &broken.replace("sped", "speed"), true)
        .unwrap();
    h.ui.open_tab(Tab::Inspector);
    h.idle();
    h.idle();
    h.core.tick(0.0);
    assert!(h.find_containing("does not run").is_none());
    assert_eq!(h.core.log.error_count(), 0);
}

#[test]
fn add_component_search_puts_the_best_match_first_for_every_component() {
    use super::inspector::{component_info, hidden_kind, ranked_components};
    use ember_runtime::core::ComponentKind;
    for &k in ComponentKind::ALL {
        if hidden_kind(k) {
            continue;
        }
        let title = component_info(k).title;
        // Its exact title, in any case, and its internal name.
        for q in [title.clone(), title.to_lowercase(), title.to_uppercase()] {
            assert_eq!(ranked_components(&q).first(), Some(&k), "query {q:?}");
        }
        assert_eq!(
            ranked_components(k.name()).first(),
            Some(&k),
            "query {:?}",
            k.name()
        );
        // A prefix of its title finds a component whose title starts with it.
        let prefix: String = title.chars().take(4).collect();
        let first = ranked_components(&prefix)[0];
        assert!(
            component_info(first)
                .title
                .to_lowercase()
                .starts_with(&prefix.to_lowercase()),
            "{prefix:?} → {}",
            component_info(first).title
        );
    }
    let first = |q: &str| component_info(ranked_components(q)[0]).title;
    assert_eq!(first("Collider"), "Collider");
    assert_eq!(first("coll"), "Collider");
    assert_eq!(first("rigid"), "Rigid Body");
    assert_eq!(first("rb"), "Rigid Body");
    assert!(ranked_components("zzzz").is_empty());
}

#[test]
fn typing_collider_and_enter_adds_the_collider() {
    use ember_runtime::core::ComponentKind;
    let mut h = Harness::with_screen(LAPTOP);
    let id = h.core.create_entity("Plate", None, None).unwrap();
    h.core.selection.set(Some(id));
    h.idle();
    h.idle();
    let add = h
        .find_containing("Add Component")
        .expect("the Add Component button");
    h.click(add.center());
    h.idle();
    h.type_text("Collider");
    h.idle();
    h.key(Key::Enter, Modifiers::NONE);
    h.idle();
    let world = h.core.active_world();
    assert!(world.has_component(id, ComponentKind::from_name("collider").unwrap()));
    assert!(!world.has_component(id, ComponentKind::from_name("foot_ik").unwrap()));
    // Arrow keys move the highlight: Down + Enter takes the second match.
    h.idle();
    let add = h
        .find_containing("Add Component")
        .expect("the Add Component button");
    h.click(add.center());
    h.idle();
    h.type_text("light");
    h.idle();
    let second = super::inspector::ranked_components("light")[1];
    h.key(Key::ArrowDown, Modifiers::NONE);
    h.idle();
    h.key(Key::Enter, Modifiers::NONE);
    h.idle();
    assert!(h.core.active_world().has_component(id, second));
}

/// Lena hovered NavMesh Bounds and learned nothing: every field label
/// says what it means and in which unit, in the generic inspector and in
/// hand-made ones (the Transform's Position).
#[test]
fn field_labels_explain_themselves_on_hover() {
    use ember_runtime::core::ComponentKind;
    let mut h = Harness::with_screen(LAPTOP);
    let id = h.core.create_entity("NavMesh", None, None).unwrap();
    h.core
        .edit("nav", |w, _| {
            w.add_default_component(id, ComponentKind::from_name("nav_mesh_surface").unwrap())
                .map_err(|e| crate::core::EditorError::Invalid(e.to_string()))
        })
        .unwrap();
    h.core.selection.set(Some(id));
    h.idle();
    h.idle();
    let hover_tip = |h: &mut Harness, label: &str, needle: &str| {
        let inspector = h.panel(&Tab::Inspector);
        let at = h
            .find_in(label, inspector)
            .unwrap_or_else(|| panic!("no {label} row"));
        h.hover(at.center());
        for _ in 0..90 {
            h.idle();
            if h.find_containing(needle).is_some() {
                return;
            }
        }
        panic!("no tooltip {needle:?} on {label}");
    };
    hover_tip(&mut h, "Bounds", "bake box");
    hover_tip(&mut h, "Cell size", "voxel size (m)");
    hover_tip(&mut h, "Position", "metres");
}
