//! Designed inspectors for the three light types, and the light direction
//! controls shared with the Scene Settings' Sun section.
//!
//! Every light shows the same rows in the same order — Colour, Temperature,
//! Intensity (with its physical unit), then Range and cone angles where they
//! apply, the light's Direction, and Shadows — instead of the reflected
//! struct's alphabetical "Temperature … Use temperature" with a Kelvin value
//! of `6500.000`. Temperature is one row (a switch and a Kelvin slider with
//! the black-body swatch and common presets); angles are sliders in degrees.
//!
//! **Direction.** A light's Euler rotation is a poor control: turning a sun
//! around the world's vertical axis changes all three Euler angles. The
//! direction rows edit the two angles that matter instead — elevation (how
//! high the light comes from, 90° = straight down) and azimuth (the compass
//! direction it comes from) — and write a roll-free rotation back to the
//! entity's transform (respecting its parent). The scene view's rotate tool
//! also always turns lights in local space (see
//! [`effective_gizmo_space`]), so dragging the pitch ring changes elevation
//! alone.

use egui::{RichText, Ui};
use ember_runtime::core::glam::{Quat, Vec3};
use ember_runtime::core::lookdev::{DEFAULT_TEMPERATURE, SpotLight};
use ember_runtime::core::{DirectionalLight, EntityId, PointLight, Transform, World};
use ember_runtime::renderer::color::{MAX_KELVIN, MIN_KELVIN, kelvin_to_linear_rgb};

use super::icons;
use super::light_units::{self, LightQuantity};
use super::prop_rows;
use super::theme::PALETTE;
use crate::gizmo::{GizmoMode, GizmoSpace};

/// Common colour temperatures offered by the Temperature row's menu.
pub const TEMPERATURE_PRESETS: [(&str, f32); 8] = [
    ("Candle", 1900.0),
    ("Tungsten bulb", 2700.0),
    ("Halogen", 3200.0),
    ("Sunrise / sunset", 3500.0),
    ("Moonlight", 4100.0),
    ("Noon daylight", 5600.0),
    ("Overcast sky", 6500.0),
    ("Blue sky", 10000.0),
];

/// Largest elevation or tilt edited by the direction rows (degrees); the
/// straight-down pose has no defined azimuth, so it stops just short.
pub const MAX_ELEVATION: f32 = 89.9;

/// The direction a light with world rotation `rot` comes from, as
/// `(elevation, azimuth)` in degrees: elevation is the angle the light
/// points below the horizon (90 = straight down, negative = upwards);
/// azimuth is the compass direction of the source around +Y, 0 at +Z and
/// 90 at +X, in `[0, 360)`.
pub fn direction_of(rot: Quat) -> (f32, f32) {
    let f = (rot * Vec3::NEG_Z).normalize_or(Vec3::NEG_Z);
    let elevation = (-f.y).clamp(-1.0, 1.0).asin().to_degrees();
    // The source lies opposite the light's forward direction.
    let s = -f;
    let horizontal = s.x * s.x + s.z * s.z;
    let azimuth = if horizontal > 1e-8 {
        s.x.atan2(s.z)
    } else {
        // Straight up or down: read the heading from the light's right axis.
        let r = rot * Vec3::X;
        (-r.z).atan2(r.x)
    };
    let mut azimuth = azimuth.to_degrees().rem_euclid(360.0);
    if azimuth >= 360.0 {
        azimuth = 0.0;
    }
    // `+ 0.0` turns a negative zero into 0 (no "-0°" in the inspector).
    (elevation + 0.0, azimuth + 0.0)
}

/// The roll-free world rotation of a light coming from `azimuth` at
/// `elevation` (degrees, see [`direction_of`]).
pub fn rotation_of(elevation: f32, azimuth: f32) -> Quat {
    let e = elevation.clamp(-MAX_ELEVATION, MAX_ELEVATION).to_radians();
    Quat::from_rotation_y(azimuth.to_radians()) * Quat::from_rotation_x(-e)
}

/// The world rotation of an entity's parent (identity for a root).
pub fn parent_rotation(world: &World, id: EntityId) -> Quat {
    world
        .parent(id)
        .map(|p| world.global_transform(p).to_transform().rotation)
        .unwrap_or(Quat::IDENTITY)
}

/// The space the rotate gizmo uses for an entity: aimed lights
/// (directional and spot) always turn in local space, so their pitch ring
/// changes elevation alone; everything else, and the move and scale tools
/// on lights, follow the toolbar's choice.
pub fn effective_gizmo_space(
    world: &World,
    id: EntityId,
    mode: GizmoMode,
    chosen: GizmoSpace,
) -> GizmoSpace {
    if mode == GizmoMode::Rotate && is_aimed_light(world, id) {
        GizmoSpace::Local
    } else {
        chosen
    }
}

/// Whether an entity is a light whose rotation aims it (directional, spot
/// or area).
pub fn is_aimed_light(world: &World, id: EntityId) -> bool {
    world.has::<DirectionalLight>(id)
        || world.has::<SpotLight>(id)
        || world.has::<ember_runtime::core::lighting::AreaLight>(id)
}

/// The Elevation / Azimuth rows editing a light's transform. `local` is the
/// entity's transform, `parent` its parent's world rotation. Returns true
/// when the transform changed.
pub fn direction_rows(
    u: &mut Ui,
    labels: (&str, &str),
    local: &mut Transform,
    parent: Quat,
) -> bool {
    let world = parent * local.rotation;
    let (mut elevation, mut azimuth) = direction_of(world);
    let mut changed = prop_rows::slider(
        u,
        labels.0,
        "How high the light comes from: 90° shines straight down, 0° along the horizon, negative values shine upwards.",
        &mut elevation,
        45.0,
        -MAX_ELEVATION..=MAX_ELEVATION,
        "°",
    );
    changed |= prop_rows::slider(
        u,
        labels.1,
        "Compass direction the light comes from, around the vertical axis: 0° from +Z, 90° from +X, 180° from −Z.",
        &mut azimuth,
        0.0,
        0.0..=360.0,
        "°",
    );
    if changed {
        let next = parent.inverse() * rotation_of(elevation, azimuth);
        if next.is_finite() {
            local.rotation = next.normalize();
            return true;
        }
    }
    false
}

/// The black-body colour of `kelvin` as an sRGB swatch colour.
fn kelvin_swatch(kelvin: f32) -> egui::Color32 {
    let c = kelvin_to_linear_rgb(kelvin);
    let c = c / c.max_element().max(1e-6);
    egui::Rgba::from_rgb(c.x, c.y, c.z).into()
}

/// The Temperature row: a switch, the Kelvin slider (disabled while off),
/// the black-body swatch and a presets menu. Returns true when changed.
pub fn temperature_row(u: &mut Ui, use_temperature: &mut bool, kelvin: &mut f32) -> bool {
    let differs = *use_temperature || prop_rows::differs(*kelvin, DEFAULT_TEMPERATURE);
    let before = *kelvin;
    // While a value is typed it passes through partial numbers ("3" on the way to
    // "3800"); clamping those would rewrite the text being typed, so the range is applied
    // once the field is left.
    let (mut typing, mut committed) = (false, false);
    let (mut changed, reset) = prop_rows::prop(
        u,
        "Temperature",
        "Tint the light with the colour of a black body at this temperature (Kelvin), multiplied with Colour. Lower is warmer: a candle is about 1900 K, daylight 5600 K, a blue sky 10000 K.",
        differs,
        |u| {
            let mut c = false;
            // The presets menu is placed first, at the right end, so the
            // slider takes what is left and the row never grows past the
            // panel (a wider row widens every row after it).
            u.with_layout(egui::Layout::right_to_left(egui::Align::Center), |u| {
                u.add_enabled_ui(*use_temperature, |u| {
                    u.menu_button(RichText::new(icons::CARET_DOWN).size(12.0), |m| {
                        for (name, k) in TEMPERATURE_PRESETS {
                            if m.button(format!("{name}  ·  {k:.0} K")).clicked() {
                                *kelvin = k;
                                c = true;
                                m.close();
                            }
                        }
                    })
                    .response
                    .on_hover_text("Common light temperatures");
                });
                u.with_layout(egui::Layout::left_to_right(egui::Align::Center), |u| {
                    c |= u.checkbox(use_temperature, "").changed();
                    u.add_enabled_ui(*use_temperature, |u| {
                        let (rect, _) =
                            u.allocate_exact_size(egui::vec2(14.0, 14.0), egui::Sense::hover());
                        u.painter().rect_filled(rect, 3.0, kelvin_swatch(*kelvin));
                        // The value box ("20000 K") needs about 84 points; in
                        // a narrow panel the slider gives way to the box alone.
                        let room = u.available_width() - 84.0;
                        let r = if room >= 40.0 {
                            u.spacing_mut().slider_width = room;
                            super::widgets::add_slider(
                                u,
                                egui::Slider::new(kelvin, MIN_KELVIN..=20000.0)
                                    .logarithmic(true)
                                    .clamping(egui::SliderClamping::Never)
                                    .suffix(" K")
                                    .fixed_decimals(0),
                            )
                        } else {
                            super::widgets::number(
                                u,
                                egui::DragValue::new(kelvin)
                                    .range(MIN_KELVIN..=MAX_KELVIN)
                                    .clamp_existing_to_range(false)
                                    .speed(10.0)
                                    .suffix(" K")
                                    .fixed_decimals(0),
                            )
                        };
                        c |= r.changed();
                        typing = r.has_focus();
                        committed = r.lost_focus();
                    });
                });
            });
            c
        },
    );
    if reset {
        *use_temperature = false;
        *kelvin = DEFAULT_TEMPERATURE;
        changed = true;
    }
    if !kelvin.is_finite() {
        *kelvin = before;
        return false;
    }
    if (changed && !typing) || committed {
        let clamped = kelvin.clamp(MIN_KELVIN, MAX_KELVIN);
        changed |= clamped != *kelvin;
        *kelvin = clamped;
    }
    changed
}

/// A shadows row with the light-specific explanation.
fn shadows_row(u: &mut Ui, v: &mut bool, default: bool, local: bool) -> bool {
    prop_rows::toggle(
        u,
        "Cast shadows",
        if local {
            "Render a shadow map for this light. Point and spot shadows share the scene's budget (Scene Settings ▸ Shadows ▸ Point & spot lights); the most important lights get one."
        } else {
            "Render cascaded shadow maps. Only the scene's primary sun (the first directional light that casts shadows) does; quality is set in Scene Settings ▸ Shadows."
        },
        v,
        default,
    )
}

/// A directional light's rows. `transform` and `parent` drive the Direction
/// rows (absent for an entity without a transform).
pub fn directional_ui(
    u: &mut Ui,
    l: &mut DirectionalLight,
    transform: Option<&mut Transform>,
    parent: Quat,
) -> bool {
    let d = DirectionalLight::default();
    let mut c = prop_rows::color(
        u,
        "Colour",
        "Linear colour of the light (multiplied with the temperature colour).",
        &mut l.color,
        d.color,
    );
    c |= temperature_row(u, &mut l.use_temperature, &mut l.temperature);
    c |= light_units::intensity_row(u, LightQuantity::Illuminance, &mut l.intensity);
    if let Some(t) = transform {
        c |= direction_rows(u, ("Elevation", "Azimuth"), t, parent);
    }
    c |= shadows_row(u, &mut l.cast_shadows, d.cast_shadows, false);
    c
}

/// A point light's rows.
pub fn point_ui(u: &mut Ui, l: &mut PointLight) -> bool {
    let d = PointLight::default();
    let mut c = prop_rows::color(
        u,
        "Colour",
        "Linear colour of the light (multiplied with the temperature colour).",
        &mut l.color,
        d.color,
    );
    c |= temperature_row(u, &mut l.use_temperature, &mut l.temperature);
    c |= light_units::intensity_row(u, LightQuantity::LuminousIntensity, &mut l.intensity);
    c |= prop_rows::drag(
        u,
        "Range",
        "Distance at which the light has faded to nothing.",
        &mut l.range,
        d.range,
        0.1,
        0.01..=1e4,
        " m",
    );
    c |= shadows_row(u, &mut l.cast_shadows, d.cast_shadows, true);
    c
}

/// A spot light's rows. The inner angle never exceeds the outer one.
pub fn spot_ui(
    u: &mut Ui,
    l: &mut SpotLight,
    transform: Option<&mut Transform>,
    parent: Quat,
) -> bool {
    let d = SpotLight::default();
    let mut c = prop_rows::color(
        u,
        "Colour",
        "Linear colour of the light (multiplied with the temperature colour).",
        &mut l.color,
        d.color,
    );
    c |= temperature_row(u, &mut l.use_temperature, &mut l.temperature);
    c |= light_units::intensity_row(u, LightQuantity::LuminousIntensity, &mut l.intensity);
    c |= prop_rows::drag(
        u,
        "Range",
        "Distance at which the light has faded to nothing.",
        &mut l.range,
        d.range,
        0.1,
        0.01..=1e4,
        " m",
    );
    let outer_changed = prop_rows::slider(
        u,
        "Cone angle",
        "Angle from the beam's axis to the edge of the light cone.",
        &mut l.outer_angle,
        d.outer_angle,
        1.0..=89.0,
        "°",
    );
    let inner_changed = prop_rows::slider(
        u,
        "Inner angle",
        "Angle from the axis to the edge of the fully lit core; between it and the cone angle the light fades out. Equal angles give a hard edge.",
        &mut l.inner_angle,
        d.inner_angle,
        0.0..=89.0,
        "°",
    );
    // Only an edit is fixed up (keeping the angle the user moved; the other
    // follows). A stored inner angle above the outer one is shown as it is:
    // selecting a light must never edit it.
    if l.inner_angle > l.outer_angle {
        if outer_changed {
            l.inner_angle = l.outer_angle;
        } else if inner_changed {
            l.outer_angle = l.inner_angle;
        }
    }
    c |= outer_changed || inner_changed;
    if let Some(t) = transform {
        c |= direction_rows(u, ("Tilt", "Heading"), t, parent);
    }
    c |= shadows_row(u, &mut l.cast_shadows, d.cast_shadows, true);
    c
}

/// The hierarchy icon of the light types without one of their own there
/// (spot and area lights).
pub fn entity_icon(world: &World, id: EntityId) -> Option<(&'static str, egui::Color32)> {
    if world.has::<SpotLight>(id) {
        Some((icons::FLASHLIGHT, light_icon_color()))
    } else if world.has::<ember_runtime::core::lighting::AreaLight>(id) {
        Some((icons::SQUARE, light_icon_color()))
    } else {
        None
    }
}

/// The hierarchy colour of light icons.
pub fn light_icon_color() -> egui::Color32 {
    egui::Color32::from_rgb(0xf0, 0xcf, 0x6a)
}

/// A faint line under the light rows explaining where to aim.
pub fn aim_hint(u: &mut Ui) {
    u.label(
        RichText::new("Aim with Elevation/Azimuth, or rotate the light in the Scene view (it turns in local space).")
            .small()
            .color(PALETTE.text_faint),
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    fn close(a: f32, b: f32) -> bool {
        (a - b).abs() < 1e-3
    }

    #[test]
    fn directions_round_trip() {
        for (e, a) in [
            (45.0, 0.0),
            (30.0, 90.0),
            (10.0, 200.0),
            (-20.0, 359.0),
            (89.0, 45.0),
        ] {
            let (e2, a2) = direction_of(rotation_of(e, a));
            assert!(close(e, e2), "elevation {e} -> {e2}");
            assert!(
                close(a, a2) || close((a - a2).abs(), 360.0),
                "azimuth {a} -> {a2}"
            );
        }
    }

    #[test]
    fn elevation_and_azimuth_mean_what_they_say() {
        // Elevation 90 shines straight down.
        let down = rotation_of(89.9, 0.0) * Vec3::NEG_Z;
        assert!(down.y < -0.999, "{down}");
        // Azimuth 90: the light comes from +X, so it shines towards -X.
        let f = rotation_of(0.0, 90.0) * Vec3::NEG_Z;
        assert!((f - Vec3::NEG_X).length() < 1e-4, "{f}");
        // The default "Create > Directional Light" pose reads sensibly.
        let t = Transform::from_translation(Vec3::new(0.0, 6.0, 0.0))
            .looking_at(Vec3::new(-0.4, 0.0, -0.6), Vec3::Y);
        let (e, a) = direction_of(t.rotation);
        assert!(e > 60.0 && e < 90.0, "{e}");
        assert!((0.0..360.0).contains(&a));
    }

    #[test]
    fn turning_around_the_vertical_changes_azimuth_only() {
        let r = rotation_of(40.0, 30.0);
        let turned = Quat::from_rotation_y(25f32.to_radians()) * r;
        let (e, a) = direction_of(turned);
        assert!(close(e, 40.0) && close(a, 55.0), "{e} {a}");
    }

    #[test]
    fn straight_down_keeps_a_heading() {
        let r = Quat::from_rotation_y(1.0) * Quat::from_rotation_x(-std::f32::consts::FRAC_PI_2);
        let (e, a) = direction_of(r);
        assert!(close(e, 90.0), "{e}");
        assert!(close(a, 1f32.to_degrees()), "{a}");
    }

    #[test]
    fn aimed_lights_always_rotate_locally() {
        let mut w = World::new();
        let sun = w.spawn();
        w.insert(sun, DirectionalLight::default()).unwrap();
        let spot = w.spawn();
        w.insert(spot, SpotLight::default()).unwrap();
        let lamp = w.spawn();
        w.insert(lamp, PointLight::default()).unwrap();
        let cube = w.spawn();
        for id in [sun, spot] {
            assert_eq!(
                effective_gizmo_space(&w, id, GizmoMode::Rotate, GizmoSpace::World),
                GizmoSpace::Local
            );
            assert_eq!(
                effective_gizmo_space(&w, id, GizmoMode::Translate, GizmoSpace::World),
                GizmoSpace::World,
                "moving keeps the toolbar's space"
            );
        }
        for id in [cube, lamp] {
            assert_eq!(
                effective_gizmo_space(&w, id, GizmoMode::Rotate, GizmoSpace::World),
                GizmoSpace::World,
                "only aimed lights"
            );
        }
        assert!(entity_icon(&w, spot).is_some() && entity_icon(&w, sun).is_none());
        let panel = w.spawn_named("panel");
        w.insert(panel, ember_runtime::core::lighting::AreaLight::default())
            .unwrap();
        assert!(is_aimed_light(&w, panel));
        assert_eq!(entity_icon(&w, panel).map(|(i, _)| i), Some(icons::SQUARE));
    }

    #[test]
    fn presets_are_valid_temperatures() {
        for (_, k) in TEMPERATURE_PRESETS {
            assert!((MIN_KELVIN..=MAX_KELVIN).contains(&k));
        }
        let warm = kelvin_swatch(1900.0);
        let cold = kelvin_swatch(10000.0);
        assert!(warm.r() > warm.b() && cold.b() > cold.r());
    }

    #[test]
    fn a_parented_light_keeps_its_world_direction() {
        let parent = Quat::from_rotation_y(0.7) * Quat::from_rotation_z(0.3);
        let mut local = Transform::default();
        let ctx = egui::Context::default();
        let mut out = ctx.run_ui(egui::RawInput::default(), |root| {
            egui::CentralPanel::default().show(root, |u| {
                // Display alone never changes the transform.
                assert!(!direction_rows(u, ("E", "A"), &mut local, parent));
            });
        });
        out.textures_delta.clear();
        assert_eq!(local, Transform::default());
        // Writing a direction stores the local rotation that gives it.
        let want = rotation_of(35.0, 120.0);
        local.rotation = parent.inverse() * want;
        let (e, a) = direction_of(parent * local.rotation);
        assert!(close(e, 35.0) && close(a, 120.0));
    }

    /// Typing a temperature goes through partial numbers ("3", "38", ...) below the
    /// minimum; the row must not clamp them while typing (which rewrote the text: typing
    /// 3800 ended at 10000 K or more), only when the field is left.
    #[test]
    fn typed_temperatures_are_kept() {
        let key_with = |key, modifiers| egui::Event::Key {
            key,
            physical_key: None,
            pressed: true,
            repeat: false,
            modifiers,
        };
        let key = |key| key_with(key, egui::Modifiers::NONE);
        let mut results = Vec::new();
        for width in [90.0, 400.0] {
            // Tab through the row until the typed digits reach the value box.
            let typed = (1..=6).find_map(|tabs| {
                let ctx = egui::Context::default();
                let (mut on, mut kelvin) = (true, 6500.0);
                let mut frame = |events: Vec<egui::Event>| {
                    let input = egui::RawInput {
                        events,
                        ..Default::default()
                    };
                    let mut out = ctx.run_ui(input, |u| {
                        u.allocate_ui(egui::vec2(width, 20.0), |u| {
                            temperature_row(u, &mut on, &mut kelvin);
                        });
                    });
                    out.textures_delta.clear();
                };
                frame(Vec::new());
                for _ in 0..tabs {
                    frame(vec![key(egui::Key::Tab)]);
                }
                frame(vec![key_with(egui::Key::A, egui::Modifiers::COMMAND)]);
                for c in ["3", "8", "0", "0"] {
                    frame(vec![egui::Event::Text(c.into())]);
                }
                frame(vec![key(egui::Key::Enter)]);
                frame(Vec::new());
                (kelvin != 6500.0).then_some(kelvin)
            });
            results.push(typed);
        }
        assert_eq!(results, vec![Some(3800.0); 2]);
    }
}
