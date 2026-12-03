//! End-to-end tests of the look-development panels (Scene Settings, light
//! and particle colour fields, layout stability) driven through the whole
//! editor layout with real egui input (see [`super::harness`]).

use egui::{Event, Key, Modifiers, Pos2, Rect};
use ember_runtime::core::EntityId;
use ember_runtime::core::PointLight;
use ember_runtime::core::glam::Vec3;
use ember_runtime::core::particles::ParticleEmitter;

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
