//! End-to-end tests of the look-development panels (Scene Settings, light
//! and particle colour fields, layout stability) driven through the whole
//! editor layout with real egui input (see [`super::harness`]).

use egui::{Event, Key, Modifiers, Pos2, Rect};
use ember_runtime::core::glam::Vec3;
use ember_runtime::core::particles::ParticleEmitter;
use ember_runtime::core::render_features::PostProcessVolume;
use ember_runtime::core::{DirectionalLight, EntityId, PointLight};

use super::harness::Harness;
use super::state::Tab;
use super::widgets::{ColorSpace, hex_in};

/// A harness with one selected entity carrying `setup`'s components.
fn selected(setup: impl FnOnce(&mut ember_runtime::core::World, EntityId)) -> (Harness, EntityId) {
    let mut h = Harness::new();
    let id = h.core.create_entity("Thing", None, None).unwrap();
    h.core
        .edit("setup", |w, _| {
            setup(w, id);
            Ok(())
        })
        .unwrap();
    h.core.selection.set(Some(id));
    h.idle();
    (h, id)
}

/// Scrolls the panel under `over` with the mouse wheel until `text` is
/// painted fully inside the screen, and returns its rect.
fn scroll_to(h: &mut Harness, over: Pos2, text: &str) -> Rect {
    for _ in 0..80 {
        if let Some(r) = h.find(text)
            && r.max.y < super::harness::SCREEN.y - 20.0
            && r.min.y > 40.0
        {
            // Let smooth scrolling come to rest before aiming at it.
            let mut last = r;
            for _ in 0..30 {
                h.idle();
                match h.find(text) {
                    Some(now) if now == last => return now,
                    Some(now) => last = now,
                    None => break,
                }
            }
        }
        h.frame(vec![
            Event::PointerMoved(over),
            Event::MouseWheel {
                unit: egui::MouseWheelUnit::Point,
                delta: egui::vec2(0.0, -60.0),
                phase: egui::TouchPhase::Move,
                source: egui::MouseWheelSource::Unknown,
                modifiers: Modifiers::NONE,
            },
        ]);
    }
    panic!(
        "{text} never scrolled into view: {:?}",
        h.texts_containing("#")
    )
}

/// Types `text` into the hex field showing `current` (scrolling the
/// inspector to it) and commits it with Enter.
fn type_hex(h: &mut Harness, current: &str, text: &str) {
    let over = h.panel(&Tab::Inspector).center();
    let r = scroll_to(h, over, current);
    h.click(r.center());
    h.key(Key::A, Modifiers::COMMAND);
    h.type_text(text);
    h.key(Key::Enter, Modifiers::NONE);
    h.idle();
}

#[test]
fn typed_hex_commits_on_the_particle_colour() {
    // Dmitri's entity: a point light with a particle emitter. Both cards
    // have a "Color" row; their hex fields used to share one text buffer, so
    // the light's field erased what was typed into the particles' one.
    let (mut h, id) = selected(|w, id| {
        w.insert(id, PointLight::default()).unwrap();
        w.insert(id, ParticleEmitter::default()).unwrap();
    });
    let before = h
        .core
        .active_world()
        .get::<ParticleEmitter>(id)
        .unwrap()
        .color;
    let shown = hex_in(before.truncate(), ColorSpace::Linear);
    let light = hex_in(Vec3::ONE, ColorSpace::Linear);
    assert_ne!(shown, light, "the test needs two different fields");
    type_hex(&mut h, &shown, "#FF8020");
    let after = h
        .core
        .active_world()
        .get::<ParticleEmitter>(id)
        .unwrap()
        .color;
    assert_eq!(hex_in(after.truncate(), ColorSpace::Linear), "#FF8020");
    assert_eq!(after.w, before.w, "alpha kept");
    let light_after = h.core.active_world().get::<PointLight>(id).unwrap().color;
    assert_eq!(light_after, Vec3::ONE, "the light's colour is untouched");
}

/// A harness showing the Scene Settings tab.
fn scene_settings() -> Harness {
    let mut h = Harness::new();
    h.ui.focus_tab(Tab::World);
    h.idle();
    h.idle();
    h
}

#[test]
fn scene_settings_is_a_designed_panel_with_search() {
    let mut h = scene_settings();
    for title in ["Sky & Ambient Light", "Sun", "Fog", "Exposure"] {
        assert!(
            h.find_containing(title).is_some(),
            "{title} card: {:?}",
            h.texts_containing("  ")
        );
    }
    // Designed labels, not reflected field names.
    assert!(h.find("Ambient intensity").is_some());
    assert!(h.find("Ibl intensity").is_none());
    // Search keeps the matching card (open) and drops the others.
    super::scene_settings::set_search_text(&h.ctx, "msaa");
    h.idle();
    h.idle();
    assert!(h.find_containing("Anti-aliasing").is_some());
    assert!(h.find_containing("Fog").is_none());
    // MSAA is a dropdown of the supported counts.
    let combo = h.find("Off").expect("MSAA dropdown shows Off");
    h.click(combo.center());
    h.idle();
    for label in ["2×", "4×", "8×"] {
        assert!(h.find(label).is_some(), "{label} offered");
    }
    assert!(h.find("3").is_none(), "no unsupported count");
    let four = h.find("4×").unwrap();
    h.click(four.center());
    h.idle();
    assert_eq!(h.core.settings.environment.msaa_samples, 4);
    assert_eq!(h.core.history.undo_label(), Some("Scene settings"));
    super::scene_settings::set_search_text(&h.ctx, "");
}

#[test]
fn the_sun_is_edited_and_selected_from_scene_settings() {
    let mut h = scene_settings();
    let sun = super::scene_settings::sun::find_sun(&h.core.world).expect("the template has a sun");
    let select = h.find("Select").expect("the Sun card offers Select");
    h.click(select.center());
    h.idle();
    assert_eq!(h.core.selection.primary(), Some(sun));
    // Its light rows are the light inspector's: temperature, elevation.
    assert!(h.find("Temperature").is_some());
    assert!(h.find("Elevation").is_some());
    // Without a sun the card offers to create one.
    h.core
        .edit("remove sun", |w, _| {
            w.despawn(sun).ok();
            Ok(())
        })
        .unwrap();
    h.idle();
    let create = h.find_containing("Create sun").expect("Create sun button");
    h.click(create.center());
    h.idle();
    assert!(super::scene_settings::sun::find_sun(&h.core.world).is_some());
}

#[test]
fn light_inspectors_have_temperature_and_direction_rows() {
    let (h, _) = selected(|w, id| {
        w.insert(id, DirectionalLight::default()).unwrap();
    });
    assert!(h.find("-0").is_none(), "no negative zero angles");
    let inspector = h.panel(&Tab::Inspector);
    for label in [
        "Colour",
        "Temperature",
        "Intensity",
        "Elevation",
        "Azimuth",
        "Cast shadows",
    ] {
        assert!(
            h.find_in(label, inspector).is_some(),
            "{label} row: {:?}",
            h.texts_containing("")
        );
    }
}

#[test]
fn ticking_global_on_a_volume_does_not_move_the_rows_below() {
    // Dmitri ticked "Global", Size/Blend vanished and his next click hit
    // the Temperature slider: rows are disabled now, never hidden.
    let (mut h, id) = selected(|w, id| {
        w.insert(id, PostProcessVolume::default()).unwrap();
    });
    let over = h.panel(&Tab::Inspector).center();
    let before = scroll_to(&mut h, over, "Temperature");
    h.core
        .edit("global", |w, _| {
            if let Some(mut v) = w.get_mut::<PostProcessVolume>(id) {
                v.global = !v.global;
            }
            Ok(())
        })
        .unwrap();
    h.idle();
    h.idle();
    let after = h.find("Temperature").expect("still shown");
    assert_eq!(before, after, "the Temperature row stayed in place");
}
