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
    scroll_until(h, over, text, |h| h.find(text))
}

/// [`scroll_to`] for a text painted as part of a longer one (a card
/// header's "caret  icon  Title").
fn scroll_to_containing(h: &mut Harness, over: Pos2, text: &str) -> Rect {
    scroll_until(h, over, text, |h| h.find_containing(text))
}

fn scroll_until(
    h: &mut Harness,
    over: Pos2,
    text: &str,
    find: impl Fn(&Harness) -> Option<Rect>,
) -> Rect {
    for _ in 0..80 {
        if let Some(r) = find(h)
            && r.max.y < super::harness::SCREEN.y - 20.0
            && r.min.y > 40.0
        {
            // Let smooth scrolling come to rest before aiming at it.
            let mut last = r;
            for _ in 0..30 {
                h.idle();
                match find(h) {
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
    // The colour is in the emitter's Start Color module card: open it.
    let over = h.panel(&Tab::Inspector).center();
    let card = scroll_to(&mut h, over, "Start Color");
    h.click(card.center());
    for _ in 0..10 {
        h.idle();
    }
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
    assert_eq!(
        h.core.history.undo_label(),
        Some("Set Anti-aliasing \u{203a} MSAA"),
        "named after the card and row"
    );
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

#[test]
fn switches_and_choices_never_move_the_cards_below() {
    // Dmitri ticked Screen-space GI: a note appeared in Ambient Occlusion
    // above it and pushed the SSGI header from under his cursor. Notes that
    // come and go with other settings keep their space now.
    let mut h = scene_settings();
    for s in [
        &super::scene_settings::ambient_occlusion::SECTION,
        &super::scene_settings::screen_space_gi::SECTION,
        &super::scene_settings::tonemapping::SECTION,
        &super::scene_settings::grading::SECTION,
    ] {
        super::scene_settings::set_open(&h.ctx, s, true);
    }
    h.core.settings.environment.ssao.enabled = true;
    h.core.settings.environment.ssgi.enabled = false;
    h.idle();
    let over = h.panel(&Tab::World).center();
    // Each tone mapper explains itself in text of its own length.
    use ember_runtime::core::scene::Tonemapping;
    // (Colour Grading's first row: AgX's text names the card itself.)
    let grading = scroll_to(&mut h, over, "Temperature");
    for t in [
        Tonemapping::AgX,
        Tonemapping::None,
        Tonemapping::Aces,
        Tonemapping::TonyMcMapface,
    ] {
        h.core.settings.environment.tonemapping = t;
        h.idle();
        h.idle();
        assert_eq!(
            h.find("Temperature"),
            Some(grading),
            "{t:?} moved the card below"
        );
    }
    let target = "Screen-space Reflections";
    scroll_to_containing(&mut h, over, target);
    // Let the smooth scroll's last pixel settle.
    for _ in 0..60 {
        h.idle();
    }
    let before = h.find_containing(target).unwrap();
    let ssgi_before = h.find_containing("Screen-space GI").unwrap();
    let check = |h: &mut Harness, what: &str, change: &dyn Fn(&mut Harness)| {
        change(h);
        h.idle();
        h.idle();
        let after = h.find_containing(target).expect("still shown");
        assert_eq!(before.min, after.min, "{what} moved {target}");
        // (Its text may grow by the "modified" dot; it must not move.)
        assert_eq!(
            h.find_containing("Screen-space GI").unwrap().min,
            ssgi_before.min,
            "{what} moved the SSGI header"
        );
    };
    check(&mut h, "turning SSGI on", &|h| {
        h.core.settings.environment.ssgi.enabled = true;
    });
    assert!(
        h.find_containing("Screen-space GI is on and replaces this")
            .is_some(),
        "the note says so"
    );
    check(&mut h, "turning AO off", &|h| {
        h.core.settings.environment.ssao.enabled = false;
    });
    check(&mut h, "turning both back", &|h| {
        h.core.settings.environment.ssao.enabled = true;
        h.core.settings.environment.ssgi.enabled = false;
    });
}

#[test]
fn scene_settings_edits_are_named_in_the_history() {
    use super::scene_settings::edit_name;
    assert_eq!(
        edit_name("Fog", None, false, false, Some("Density")),
        "Set Fog \u{203a} Density"
    );
    assert_eq!(
        edit_name("Bloom", Some(true), false, false, None),
        "Turn on Bloom"
    );
    assert_eq!(
        edit_name("Bloom", Some(false), false, false, Some("Intensity")),
        "Turn off Bloom"
    );
    assert_eq!(edit_name("Fog", None, true, false, None), "Reset Fog");
    assert_eq!(edit_name("Fog", None, false, true, None), "Paste Fog");
    assert_eq!(edit_name("Sky", None, false, false, None), "Set Sky");
}

/// Settings no row of the panel would write: inverted pairs, values
/// outside every slider and drag range, HDR colours and stored values the
/// renderer does not support. `inverted` flips the pairs the other way.
fn odd_settings(s: &mut ember_runtime::core::scene::SceneSettings, inverted: bool) {
    use ember_runtime::core::lookdev::FogMode;
    s.gravity = Vec3::new(0.0, -100.0, 0.0);
    let e = &mut s.environment;
    e.exposure_ev = 30.0;
    e.ibl_intensity = 30.0;
    e.sky_intensity = 40.0;
    e.sky_tint = Vec3::new(8.0, 4.0, 0.0);
    e.hdri_rotation = 270.0;
    e.show_skybox = inverted;
    e.clear_color = Vec3::splat(3.0);
    e.msaa_samples = 3;
    e.bloom.enabled = true;
    e.bloom.threshold = 0.0;
    e.bloom.intensity = 2.0;
    e.ssao.enabled = true;
    e.ssao.radius = 50.0;
    e.ssao.intensity = 9.0;
    e.ssao.direct_lighting = 4.0;
    let sh = &mut e.shadows;
    sh.cascades = 9;
    sh.resolution = 64;
    sh.max_distance = 5000.0;
    sh.pcf_radius = 20.0;
    sh.local_shadows = true;
    sh.max_local_shadows = 40;
    sh.local_atlas_resolution = 512;
    sh.local_tile_resolution = 1024;
    let f = &mut e.fog;
    f.enabled = true;
    f.mode = if inverted {
        FogMode::Exponential
    } else {
        FogMode::Linear
    };
    (f.start, f.end) = if inverted { (-5.0, 1e6) } else { (50.0, 10.0) };
    f.density = 5.0;
    f.max_opacity = 3.0;
    f.sky_amount = -1.0;
    f.sky_tint = 2.0;
    f.sun_scattering = 9.0;
    f.color = Vec3::new(5.0, 0.0, 0.0);
    f.height_fog = true;
    f.height = -1e6;
    f.height_density = 0.0;
    f.height_falloff = 50.0;
    let a = &mut e.auto_exposure;
    a.enabled = true;
    (a.min_ev100, a.max_ev100) = if inverted { (23.0, 7.0) } else { (-5.0, 33.0) };
    a.speed_up = 50.0;
    a.speed_down = -1.0;
    let g = &mut e.grading;
    g.exposure_compensation = 12.0;
    g.temperature = 300.0;
    g.tint = -300.0;
    g.contrast = 5.0;
    g.saturation = -1.0;
    g.lift = Vec3::new(2.0, -2.0, 0.5);
    g.gamma = Vec3::new(0.0, 9.0, 1.0);
    g.gain = Vec3::splat(-3.0);
    g.lut_strength = 3.0;
    g.vignette_intensity = if inverted { 0.0 } else { 2.0 };
    g.vignette_smoothness = 0.0;
    g.chromatic_aberration = 5.0;
    g.grain_intensity = -1.0;
}

#[test]
fn displaying_every_section_and_light_never_changes_values() {
    use ember_runtime::core::Transform;
    use ember_runtime::core::glam::{EulerRot, Quat};
    use ember_runtime::core::lookdev::SpotLight;

    use super::scene_settings::{self, sections::SECTIONS};

    for inverted in [false, true] {
        let mut h = Harness::new();
        odd_settings(&mut h.core.settings, inverted);
        // A sun with odd values too (the Sun section edits it in place).
        let sun = h.core.create_entity("Sun", None, None).unwrap();
        h.core
            .edit("sun", |w, _| {
                w.insert(
                    sun,
                    DirectionalLight {
                        intensity: -2.0,
                        use_temperature: true,
                        temperature: 90_000.0,
                        color: Vec3::new(9.0, 0.0, 0.0),
                        ..DirectionalLight::default()
                    },
                )
                .unwrap();
                // A rolled rotation the direction rows cannot express.
                w.insert(
                    sun,
                    Transform {
                        rotation: Quat::from_euler(EulerRot::XYZ, 0.3, 1.0, 2.0),
                        ..Transform::default()
                    },
                )
                .unwrap();
                Ok(())
            })
            .unwrap();
        h.core.dirty = false;
        let before = h.core.settings.clone();
        let sun_before = *h.core.world.get::<DirectionalLight>(sun).unwrap();
        let sun_rot = h.core.world.get::<Transform>(sun).unwrap().rotation;
        let depth = h.core.history.undo_len();
        for s in SECTIONS {
            scene_settings::set_open(&h.ctx, s, true);
        }
        h.ui.focus_tab(Tab::World);
        for _ in 0..4 {
            h.idle();
        }
        for label in [
            "Max opacity",
            "Camera EV100 limits",
            "Max lights",
            "Exposure offset",
            "Threshold",
        ] {
            assert!(h.find(label).is_some(), "{label} is drawn");
        }
        assert_eq!(h.core.settings, before, "inverted: {inverted}");
        assert_eq!(
            *h.core.world.get::<DirectionalLight>(sun).unwrap(),
            sun_before
        );
        assert_eq!(
            h.core.world.get::<Transform>(sun).unwrap().rotation,
            sun_rot
        );
        assert!(!h.core.dirty, "inverted: {inverted}");
        assert_eq!(
            h.core.history.undo_len(),
            depth,
            "{:?}",
            h.core.history.undo_label()
        );
    }

    // Every light inspector, selected with inconsistent values.
    let odd_spot = SpotLight {
        inner_angle: 40.0,
        outer_angle: 30.0,
        range: 0.0,
        intensity: -1.0,
        use_temperature: true,
        temperature: 100.0,
        ..SpotLight::default()
    };
    let wide_spot = SpotLight {
        inner_angle: 95.0,
        outer_angle: 120.0,
        ..SpotLight::default()
    };
    let odd_point = PointLight {
        range: 1e9,
        use_temperature: true,
        temperature: 1e6,
        color: Vec3::splat(-1.0),
        ..PointLight::default()
    };
    let (mut h, spot) = selected(|w, id| {
        w.insert(id, odd_spot).unwrap();
    });
    let other = h.core.create_entity("Other spot", None, None).unwrap();
    let lamp = h.core.create_entity("Lamp", None, None).unwrap();
    h.core
        .edit("lights", |w, _| {
            w.insert(other, wide_spot).unwrap();
            w.insert(lamp, odd_point).unwrap();
            Ok(())
        })
        .unwrap();
    h.core.dirty = false;
    let depth = h.core.history.undo_len();
    for id in [spot, other, lamp] {
        h.core.selection.set(Some(id));
        h.ui.focus_tab(Tab::Inspector);
        for _ in 0..4 {
            h.idle();
        }
        assert!(
            h.find("Temperature").is_some(),
            "the light's rows are drawn"
        );
    }
    assert_eq!(*h.core.world.get::<SpotLight>(spot).unwrap(), odd_spot);
    assert_eq!(*h.core.world.get::<SpotLight>(other).unwrap(), wide_spot);
    assert_eq!(*h.core.world.get::<PointLight>(lamp).unwrap(), odd_point);
    assert!(!h.core.dirty);
    assert_eq!(
        h.core.history.undo_len(),
        depth,
        "{:?}",
        h.core.history.undo_label()
    );
}

#[test]
fn undoing_a_settings_edit_sticks_while_the_panel_is_open() {
    // The fog fix-up once re-applied an undone edit on the next frame.
    let mut h = scene_settings();
    h.core
        .edit("fog", |_, s| {
            s.environment.fog.enabled = true;
            s.environment.fog.start = 50.0;
            s.environment.fog.end = 10.0;
            Ok(())
        })
        .unwrap();
    super::scene_settings::set_search_text(&h.ctx, "fog");
    for _ in 0..3 {
        h.idle();
    }
    assert_eq!(h.core.settings.environment.fog.end, 10.0);
    h.core.undo().unwrap();
    for _ in 0..3 {
        h.idle();
    }
    assert!(!h.core.settings.environment.fog.enabled, "the undo stuck");
    assert!(h.core.history.redo_label().is_some());
}

#[test]
fn paste_settings_reads_text_copied_in_another_editor() {
    let mut h = scene_settings();
    // "Copy settings" in another editor: only the system clipboard has it.
    let mut other = ember_runtime::core::scene::SceneSettings::default();
    other.environment.bloom.intensity = 0.42;
    let bloom = super::scene_settings::sections::SECTIONS
        .iter()
        .find(|s| s.id == "bloom")
        .unwrap();
    let text = super::scene_settings::section::clipboard_text(bloom, &other);
    // Paste settings in the card's ⋮ menu asks the app for the clipboard.
    super::scene_settings::set_search_text(&h.ctx, "bloom");
    h.idle();
    h.idle();
    let menu = h
        .find(super::icons::DOTS_THREE_VERTICAL)
        .expect("the card menu");
    h.click(menu.center());
    h.idle();
    let paste = h.find_containing("Paste settings").expect("Paste settings");
    h.click(paste.center());
    h.idle();
    assert_eq!(
        h.ui.clipboard_wanted.as_deref(),
        Some("scene_settings:bloom")
    );
    // The app read the system clipboard; the next frame applies it.
    h.ui.clipboard_wanted = None;
    h.ui.clipboard_text = Some(("scene_settings:bloom".into(), text));
    h.idle();
    assert_eq!(h.core.settings.environment.bloom.intensity, 0.42);
    assert!(h.ui.clipboard_text.is_none(), "used once");
    // Anything else on the clipboard is refused with a message.
    let before = h.core.settings.clone();
    for junk in ["hello", "[1, 2]", &"x".repeat(100_000)] {
        h.ui.clipboard_text = Some(("scene_settings:bloom".into(), junk.to_string()));
        h.idle();
        assert_eq!(h.core.settings, before, "{junk:.20} was pasted");
        assert!(h.ui.status.as_ref().is_some_and(|(_, err, _)| *err));
    }
    super::scene_settings::set_search_text(&h.ctx, "");
}

#[test]
fn quick_setup_sets_the_sky_time_of_day_fog_and_brightness() {
    use crate::core::SkyPreset;
    use crate::core::sky_presets::{find_sun, matching_preset, sun_direction, time_of_day_of};
    let mut h = scene_settings();
    assert!(h.find_containing("Quick setup").is_some());
    for label in ["Sky", "Time of day", "Fog", "Brightness"] {
        assert!(h.find(label).is_some(), "{label}");
    }
    // The sky menu applies a preset (sky, exposure and sun).
    let menu = h
        .texts()
        .iter()
        .find(|(t, r)| {
            (t == "Custom" || SkyPreset::ALL.iter().any(|p| p.label() == t))
                && (r.center().y - h.find("Sky").unwrap().center().y).abs() < 8.0
        })
        .map(|(_, r)| *r)
        .expect("the sky menu");
    h.click(menu.center());
    h.idle();
    let sunset = h
        .texts()
        .iter()
        .filter(|(t, _)| t == "Sunset")
        .map(|(_, r)| *r)
        .find(|r| r.min.y > menu.max.y)
        .expect("Sunset in the open menu");
    h.click(sunset.center());
    h.idle();
    h.idle();
    assert_eq!(
        matching_preset(&h.core.settings.environment, None),
        Some(SkyPreset::Sunset)
    );
    assert_eq!(h.core.settings.environment.exposure_ev, 2.0);
    // Fog on: one click on its switch (somewhere right of the label; the
    // rest of the row is empty, so the clicks that miss do nothing).
    assert!(!h.core.settings.environment.fog.enabled);
    let fog = h.find("Fog").unwrap();
    let mut x = fog.max.x + 4.0;
    while !h.core.settings.environment.fog.enabled && x < fog.min.x + 320.0 {
        h.click(egui::pos2(x, fog.center().y));
        h.idle();
        x += 6.0;
    }
    assert!(h.core.settings.environment.fog.enabled, "fog switched on");
    assert_eq!(
        matching_preset(&h.core.settings.environment, None),
        Some(SkyPreset::Sunset),
        "only the fog changed"
    );
    // The time of day follows the sun: noon puts it high in the south.
    let sun = find_sun(&h.core.world).unwrap();
    let world = |h: &Harness| h.core.world.global_transform(sun).to_transform().rotation;
    let (e, a) = sun_direction(world(&h));
    let before = time_of_day_of(e, a);
    // The preset kept the sun's compass direction: sunrise or sunset.
    assert!(
        (before - 18.0).abs() < 0.5 || (before - 6.0).abs() < 0.5,
        "the sun is on the horizon: {before}"
    );
    h.core.set_time_of_day(12.0).unwrap();
    h.idle();
    let (e, a) = sun_direction(world(&h));
    assert!((time_of_day_of(e, a) - 12.0).abs() < 0.01);
    assert!(h.find("12:00").is_some(), "the slider shows the clock time");
}

#[test]
fn the_simple_view_folds_expert_scene_settings_and_flat_ambient() {
    // Tall, so every card is on screen.
    let mut h = Harness::with_screen(egui::vec2(1600.0, 3200.0));
    h.ui.focus_tab(Tab::World);
    h.idle();
    h.idle();
    assert!(h.find("Flat ambient colour").is_some());
    assert!(h.find_containing("Anti-aliasing").is_some());
    h.ui.prefs.inspector_simple = true;
    h.idle();
    h.idle();
    assert!(
        h.find("Flat ambient colour").is_none(),
        "left at its default"
    );
    assert!(h.find_containing("Anti-aliasing").is_none(), "folded away");
    let fold = h.find_containing("Advanced (").expect("the Advanced fold");
    h.click(fold.center());
    // Let the fold's opening animation finish.
    for _ in 0..20 {
        h.idle();
    }
    assert!(
        h.find_containing("Volumetric Fog").is_some(),
        "unfolded: {:?}",
        h.texts_containing("  ")
    );
    // A search finds every section without the fold.
    super::scene_settings::set_search_text(&h.ctx, "flat ambient");
    h.idle();
    assert!(h.find_containing("Advanced (").is_none());
    super::scene_settings::set_search_text(&h.ctx, "");
}

#[test]
fn material_asset_labels_are_inset_from_the_inspector_edge() {
    let mut h = Harness::new();
    let path = h
        .core
        .create_material("assets/materials/clay.material.ron", None, false)
        .unwrap();
    super::material_ui::open_asset(&mut h.core, &mut h.ui, &path);
    h.ui.open_tab(Tab::Inspector);
    for _ in 0..4 {
        h.idle();
    }
    // The dock leaf's rectangle; its content starts 7 points in, and the entity
    // inspector's cards inset their labels 8 more.
    let panel = h.panel(&Tab::Inspector);
    for label in ["Base color", "Metallic", "Roughness"] {
        let r = h
            .find(label)
            .unwrap_or_else(|| panic!("no {label}: {:?}", h.texts()));
        assert!(
            r.left() >= panel.left() + 12.0 && r.right() <= panel.right(),
            "{label} at {r:?} touches the edge of {panel:?}"
        );
    }
}

#[test]
fn exposed_parameters_show_their_whole_field_name_above_the_name_and_group() {
    let mut h = Harness::new();
    let (field, label) = super::material_params::exposable_fields(None)
        .into_iter()
        .filter(|(_, l)| l.contains("(stylized)"))
        .max_by_key(|(_, l)| l.len())
        .unwrap();
    let path = h
        .core
        .create_material(
            "assets/materials/toon.material.ron",
            Some(serde_json::json!({
                "parameters": [{"field": field, "name": "Edge", "group": "Look"}]
            })),
            false,
        )
        .unwrap();
    super::material_ui::open_asset(&mut h.core, &mut h.ui, &path);
    h.ui.open_tab(Tab::Inspector);
    for _ in 0..4 {
        h.idle();
    }
    let panel = h.panel(&Tab::Inspector);
    let over = panel.center();
    let whole = scroll_to(&mut h, over, &label);
    let name = h.find("Edge").expect("the name field");
    assert!(
        whole.right() <= panel.right() && name.top() >= whole.bottom() - 1.0,
        "{label} at {whole:?}, name at {name:?}"
    );
}

/// The handle of the Quick setup's time-of-day slider: the filled circle
/// between its label and the clock text on the same row.
fn time_of_day_handle(h: &Harness) -> Pos2 {
    let label = h.find("Time of day").expect("Time of day row");
    let clock = h
        .texts()
        .iter()
        .find(|(t, r)| {
            t.len() == 5
                && t.as_bytes()[2] == b':'
                && (r.center().y - label.center().y).abs() < 8.0
                && r.min.x > label.max.x
        })
        .map(|(_, r)| *r)
        .expect("the clock text next to the slider");
    let row = Rect::from_min_max(
        egui::pos2(label.max.x, label.min.y - 6.0),
        egui::pos2(clock.min.x, label.max.y + 6.0),
    );
    h.circles_in(row)
        .into_iter()
        .next()
        .expect("the slider's handle")
}

#[test]
fn dragging_the_time_of_day_slider_moves_the_rendered_sun() {
    use crate::core::sky_presets::{find_sun, sun_direction};
    use crate::rpc::methods::{CameraChoice, FrameCapture};
    let mut h = scene_settings();
    let sun = find_sun(&h.core.world).expect("the template has a sun");
    let world_dir =
        |h: &Harness| sun_direction(h.core.world.global_transform(sun).to_transform().rotation);
    let mut gpu = crate::host::HeadlessCapture::new().ok();
    let capture = |gpu: &mut Option<crate::host::HeadlessCapture>, h: &Harness| {
        gpu.as_mut()
            .map(|g| g.capture(&h.core, 64, 48, CameraChoice::Editor).unwrap())
    };
    let before_pixels = capture(&mut gpu, &h);
    let (e0, _) = world_dir(&h);
    // Drag the slider towards the evening: the sun the renderer reads
    // (its world transform) follows during the drag, not later.
    let start = h.core.time_of_day().unwrap();
    let handle = time_of_day_handle(&h);
    h.drag(handle, handle + egui::vec2(30.0, 0.0), 6);
    h.idle();
    let (e1, _) = world_dir(&h);
    assert!(
        (e1 - e0).abs() > 10.0,
        "the sun's world direction moved: {e0}° -> {e1}°"
    );
    let time = h.core.time_of_day().unwrap();
    assert!(time > start + 1.0, "later in the day: {start} -> {time}");
    assert_eq!(
        h.core.history.undo_label(),
        Some("Set Quick setup \u{203a} Time of day")
    );
    // And the frame changes with it (skipped without a GPU adapter).
    if let (Some(before), Some(after)) = (before_pixels, capture(&mut gpu, &h)) {
        let diff: u64 = before
            .iter()
            .zip(&after)
            .map(|(a, b)| u64::from(a.abs_diff(*b)))
            .sum();
        let mean = diff as f64 / before.len() as f64;
        assert!(
            mean > 2.0,
            "the rendered frame changed (mean difference {mean})"
        );
    } else {
        log::warn!("no GPU adapter: skipping the rendered half of the time-of-day test");
    }
}

#[test]
fn searching_post_finds_the_post_processing_cards_and_their_volumes() {
    let mut h = scene_settings();
    let ids = |query: &str| -> Vec<&'static str> {
        let (first, folded) = super::scene_settings::simple_split(
            super::scene_settings::sections::SECTIONS,
            query,
            false,
        );
        first.iter().chain(&folded).map(|s| s.id).collect()
    };
    for query in [
        "post",
        "PP",
        "post-processing",
        "postprocess",
        "Post-Processing",
    ] {
        let found = ids(query);
        for id in [
            "exposure",
            "tonemapping",
            "grading",
            "bloom",
            "post_volumes",
        ] {
            assert!(found.contains(&id), "{query:?} finds {id}: {found:?}");
        }
        assert!(!found.contains(&"physics"), "{query:?}: {found:?}");
    }
    // Other engines' abbreviations.
    for (query, id) in [
        ("gi", "ssgi"),
        ("ao", "ambient_occlusion"),
        ("lut", "grading"),
        ("tonemap", "tonemapping"),
    ] {
        assert!(ids(query).contains(&id), "{query:?} finds {id}");
    }
    // On screen too.
    super::scene_settings::set_search_text(&h.ctx, "post");
    h.idle();
    h.idle();
    assert!(h.find_containing("Exposure").is_some());
    // Camera settings are pointed at, not "nothing".
    super::scene_settings::set_search_text(&h.ctx, "dof");
    h.idle();
    assert!(h.find_containing("select the camera").is_some());
    // The volumes card adds one in a click and lists it.
    super::scene_settings::set_search_text(&h.ctx, "region");
    h.idle();
    h.idle();
    let add = h
        .find_containing("Add local volume")
        .expect("Add local volume button");
    h.click(add.center());
    h.idle();
    h.idle();
    let volumes: Vec<EntityId> = h
        .core
        .world
        .entities()
        .into_iter()
        .filter(|id| h.core.world.has::<PostProcessVolume>(*id))
        .collect();
    assert_eq!(volumes.len(), 1, "one volume created");
    assert!(
        !h.core
            .world
            .get::<PostProcessVolume>(volumes[0])
            .unwrap()
            .global
    );
    assert!(h.find_containing("(local)").is_some(), "listed");
    let add = h.find_containing("Add global volume").unwrap();
    h.click(add.center());
    h.idle();
    let globals = h
        .core
        .world
        .entities()
        .into_iter()
        .filter(|id| {
            h.core
                .world
                .get::<PostProcessVolume>(*id)
                .is_some_and(|v| v.global)
        })
        .count();
    assert_eq!(globals, 1);
    h.core.undo().unwrap();
    let left = h
        .core
        .world
        .entities()
        .into_iter()
        .filter(|id| h.core.world.has::<PostProcessVolume>(*id))
        .count();
    assert_eq!(left, 1, "the global volume was one undo step");
    super::scene_settings::set_search_text(&h.ctx, "");
}

#[test]
fn a_card_folds_with_its_caret_while_a_search_is_active() {
    let mut h = scene_settings();
    super::scene_settings::set_search_text(&h.ctx, "exposure");
    h.idle();
    h.idle();
    assert!(
        h.find("Speed to bright").is_some(),
        "the matching card is open"
    );
    let header = h
        .texts()
        .iter()
        .find(|(t, _)| t.ends_with("  Exposure"))
        .map(|(_, r)| *r)
        .expect("the Exposure card header");
    h.click(header.center());
    h.idle();
    assert!(h.find("Speed to bright").is_none(), "folded by its caret");
    h.click(header.center());
    h.idle();
    assert!(h.find("Speed to bright").is_some(), "and opened again");
    // A new search opens every match again.
    h.click(header.center());
    h.idle();
    super::scene_settings::set_search_text(&h.ctx, "exposur");
    h.idle();
    h.idle();
    assert!(h.find("Speed to bright").is_some());
    super::scene_settings::set_search_text(&h.ctx, "");
}

#[test]
fn auto_exposure_in_a_night_scene_stays_night_and_the_meter_reads_the_view() {
    use crate::core::SkyPreset;
    let mut h = scene_settings();
    h.core.apply_sky_preset(SkyPreset::Night).unwrap();
    super::scene_settings::set_search_text(&h.ctx, "eye adaptation");
    h.idle();
    h.idle();
    // The night preset holds auto exposure near its own exposure (+2 EV,
    // camera EV100 13), whether or not it is on.
    let a = h.core.settings.environment.auto_exposure;
    assert_eq!((a.min_ev100, a.max_ev100), (11.0, 15.0));
    // The limits are labelled as camera EV100.
    assert!(h.find("Camera EV100 limits").is_some());
    assert!(h.find_containing("EV100").is_some());
    // The meter asks the viewport for readings while the card shows.
    assert!(super::scene_settings::exposure::metering_wanted(&h.ctx));
    assert!(
        h.find_containing("open a Scene view").is_some()
            || h.find_containing("View: EV100").is_some()
    );
    // A reading from the viewport shows as numbers and a histogram.
    let reading = ember_runtime::render::ExposureReading {
        scene_ev100: 6.0,
        camera_ev100: 11.0,
        target_ev100: Some(11.0),
        histogram: vec![1.0 / 64.0; 64],
    };
    h.ctx.data_mut(|d| {
        d.insert_temp(super::scene_settings::exposure::reading_id(), reading);
    });
    h.idle();
    assert!(
        h.find_containing("View: EV100 6.0 · camera: EV100 11.0")
            .is_some(),
        "{:?}",
        h.texts_containing("EV100")
    );
    // False colour from the card, and back.
    let fc = h.find_containing("False colour view").unwrap();
    h.click(fc.center());
    h.idle();
    assert_eq!(
        ember_runtime::renderer::DebugView::ALL[usize::from(h.ui.view.debug_view)],
        ember_runtime::renderer::DebugView::FalseColor
    );
    let fc = h.find_containing("False colour view").unwrap();
    h.click(fc.center());
    h.idle();
    assert_eq!(h.ui.view.debug_view, 0);
    super::scene_settings::set_search_text(&h.ctx, "");
}

/// Review item: the scene view is never a black rectangle at launch. While the renderer
/// starts it says so in the middle of the view (the panels already work), and models
/// loading in the background are named at the top of the view.
#[test]
fn the_scene_view_says_what_it_is_waiting_for() {
    let mut h = Harness::new();
    h.ui.renderer_starting = true;
    h.idle();
    let view = h.panel(&Tab::Scene);
    let text = h
        .find_containing("Starting the renderer")
        .expect("the starting line");
    assert!(view.contains(text.center()), "{text:?} in {view:?}");
    h.ui.renderer_starting = false;
    h.ui.model_loads = vec![ember_runtime::render::ModelLoad {
        path: "assets/models/vehicles.glb".into(),
        progress: 0.4,
        seconds: 1.0,
        texture: false,
    }];
    h.idle();
    assert!(h.find_containing("Starting the renderer").is_none());
    let pill = h
        .texts()
        .iter()
        .find(|(t, r)| t.contains("vehicles.glb (40%)") && view.contains(r.center()))
        .map(|(_, r)| *r);
    assert!(pill.is_some(), "{:?}", h.texts_containing("vehicles"));
}
