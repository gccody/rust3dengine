//! Light intensity and exposure fields with their units.
//!
//! Users asked what a light's "3" means and why exposure was a multiplier in one panel and
//! stops (EV) in another; a technical artist coming from Unreal expected lumens for lamps
//! and lux for the sun. Ember stores light intensities in Ember units, physical units
//! scaled to a fixed exposure reference ([`lookdev::REFERENCE_EV100`]): a directional light's
//! intensity is an illuminance and a point, spot or area light's a luminous intensity, each
//! unit worth [`lookdev::PHYSICAL_PER_UNIT`] lux or candela. Scenes keep that on disk; the
//! rows show and take the units artists light with:
//!
//! * a directional light in **lux**;
//! * a point or spot light in **lumens** (its total output as a bare bulb, 4π × candela,
//!   Unreal's convention: narrowing a spot's cone keeps its lumens and so its brightness),
//!   with the candela next to it;
//! * an area light in **lumens** too (π × its normal intensity per emitting face, a flat
//!   Lambertian panel), with the **luminance** of its surface in nits (cd/m², how bright the
//!   panel itself looks) next to it, computed for the panel's size as it is in the scene.
//!
//! The Ember units are always shown as well, and a button on the row (a preference) types
//! them instead. Scene exposure is in stops where 0 is a camera at EV100 15, shown with the
//! equivalent camera EV100.
//!
//! The rows live in the inspector's component bodies, which do not see the preferences; the
//! current choice is mirrored into egui memory each frame by [`sync_pref`] and a click on a
//! row's unit button is handed back the same way.

use egui::{RichText, Ui};
use ember_runtime::core::lookdev;

use super::theme::PALETTE;
use super::widgets::{self, row_with_tip};

/// Lumens of a point or spot light per candela: a bare bulb sends its intensity in every
/// direction (Unreal's convention for spot lights too).
pub const LUMENS_PER_CANDELA: f32 = 4.0 * std::f32::consts::PI;

/// What kind of quantity a light's intensity is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LightQuantity {
    /// Illuminance (directional lights), shown in lux.
    Illuminance,
    /// Luminous intensity of a point or spot light, shown as the lumens of the bulb (and in
    /// candela).
    LuminousIntensity,
    /// Normal luminous intensity of an emitting surface (area lights), shown in lumens and
    /// as the surface's luminance in nits (cd/m²).
    Luminance,
}

impl LightQuantity {
    /// The unit symbol the row shows and takes.
    pub fn unit(self) -> &'static str {
        match self {
            Self::Illuminance => "lux",
            Self::LuminousIntensity | Self::Luminance => "lm",
        }
    }

    /// The row tooltip.
    pub fn tip(self) -> &'static str {
        match self {
            Self::Illuminance => {
                "Illuminance on a surface facing the light, in lux. The noon sun is about 100,000 lux, an overcast day 10,000, a lit office 500, the full moon 0.25. At exposure 0 EV (camera EV100 15, a sunny day) the default sun (118,000 lux, 3 Ember units) looks right. 1 Ember unit = 39,322 lux. The button types Ember units instead."
            }
            Self::LuminousIntensity => {
                "Light output in lumens, as for a bare bulb (4π × the candela shown next to it; a spot light's cone does not change it, as in Unreal). The illuminance at distance d is candela / d². A 60 W bulb is about 800 lm, a car headlight 1,500, a stadium floodlight 100,000+: real lamps need a scene exposure for interiors or night (about +8 to +12 EV), as a camera would. 1 Ember unit = 39,322 cd. The button types Ember units instead."
            }
            Self::Luminance => {
                "Light output of the panel in lumens (π × its intensity straight in front, per emitting face), with the luminance of its surface in nits (cd/m²) for its current size: resizing the panel keeps its output and changes the nits. An office ceiling panel is about 3,000 lm and 5,000 nits, a TV 500 nits, an overcast sky 2,000-8,000. 1 Ember unit = 39,322 cd. The button types Ember units instead."
            }
        }
    }
}

const PREF_ID: &str = "ember_light_units_in_ember";
const TOGGLE_ID: &str = "ember_light_units_in_ember_toggle";

/// Mirrors the "type Ember units" preference into egui memory for this frame's rows and
/// applies a toggle requested by a row last frame. Call once per frame before drawing.
pub fn sync_pref(ctx: &egui::Context, ember_units: &mut bool) {
    let toggled = ctx.data_mut(|d| d.remove_temp::<bool>(egui::Id::unique(TOGGLE_ID)));
    if toggled == Some(true) {
        *ember_units = !*ember_units;
    }
    let value = *ember_units;
    ctx.data_mut(|d| d.insert_temp(egui::Id::unique(PREF_ID), value));
}

fn ember_pref(u: &Ui) -> bool {
    u.data(|d| d.get_temp::<bool>(egui::Id::unique(PREF_ID)))
        .unwrap_or(false)
}

/// One way of reading an intensity: `factor` × its physical value (lux or candela) in `unit`.
#[derive(Clone, Copy, Debug, PartialEq)]
struct Reading {
    unit: &'static str,
    factor: f32,
}

impl Reading {
    fn of(self, intensity: f32) -> f32 {
        lookdev::physical_from_intensity(intensity) * self.factor
    }

    fn text(self, intensity: f32) -> String {
        format!("{} {}", format_number(self.of(intensity)), self.unit)
    }
}

/// The reading a row shows and takes, and the one it shows next to it, for a light of
/// `quantity` (`area` m² and `two_sided` for an area light).
fn readings(quantity: LightQuantity, area: f32, two_sided: bool) -> (Reading, Option<Reading>) {
    match quantity {
        LightQuantity::Illuminance => (
            Reading {
                unit: "lux",
                factor: 1.0,
            },
            None,
        ),
        LightQuantity::LuminousIntensity => (
            Reading {
                unit: "lm",
                factor: LUMENS_PER_CANDELA,
            },
            Some(Reading {
                unit: "cd",
                factor: 1.0,
            }),
        ),
        LightQuantity::Luminance => (
            Reading {
                unit: "lm",
                factor: lumens_of(1.0, two_sided) / lookdev::physical_from_intensity(1.0),
            },
            Some(Reading {
                unit: "nits",
                factor: 1.0 / area.max(1e-6),
            }),
        ),
    }
}

/// The text shown next to an intensity typed in Ember units (`ember_units`) or in the
/// quantity's own unit.
pub fn other_reading(quantity: LightQuantity, intensity: f32, ember_units: bool) -> String {
    let (primary, secondary) = readings(quantity, 1.0, false);
    side_text(primary, secondary, intensity, ember_units)
}

fn side_text(
    primary: Reading,
    secondary: Option<Reading>,
    intensity: f32,
    ember_units: bool,
) -> String {
    let secondary = secondary.map(|r| r.text(intensity));
    if ember_units {
        match secondary {
            Some(s) => format!("≈ {} · {s}", primary.text(intensity)),
            None => format!("≈ {}", primary.text(intensity)),
        }
    } else {
        let ember = format!("{} Ember", format_number(intensity));
        match secondary {
            Some(s) => format!("{s} · {ember}"),
            None => ember,
        }
    }
}

/// Emitting area (m²) of an area light `width` × `height` (a disc is the ellipse inscribed
/// in that rectangle), as scaled in the scene by `scale` (the entity's world x/y scale).
pub fn emitting_area(width: f32, height: f32, disc: bool, scale: (f32, f32)) -> f32 {
    let a = (width * scale.0).abs() * (height * scale.1).abs();
    let a = if disc {
        a * std::f32::consts::FRAC_PI_4
    } else {
        a
    };
    if a.is_finite() { a.max(1e-6) } else { 1.0 }
}

/// Luminance in nits of an area light of `intensity` (Ember units) over `area` m².
pub fn nits_of(intensity: f32, area: f32) -> f32 {
    lookdev::physical_from_intensity(intensity) / area.max(1e-6)
}

/// Total luminous flux in lumens of an area light of `intensity` (Ember units): a flat
/// Lambertian emitter sends π times its normal intensity, from each emitting face.
pub fn lumens_of(intensity: f32, two_sided: bool) -> f32 {
    let faces = if two_sided { 2.0 } else { 1.0 };
    lookdev::physical_from_intensity(intensity) * std::f32::consts::PI * faces
}

/// The intensity row of an area light (stored in Ember units, shown and typed in lumens,
/// with the luminance in nits of an emitting surface of `area` m²). Returns true when the
/// value changed.
pub fn luminance_row(u: &mut Ui, intensity: &mut f32, area: f32, two_sided: bool) -> bool {
    let tip = format!(
        "{}\n\nNow: {} lumens, {} nits over {} m².",
        LightQuantity::Luminance.tip(),
        format_number(lumens_of(*intensity, two_sided)),
        format_number(nits_of(*intensity, area)),
        format_number(area),
    );
    let (primary, secondary) = readings(LightQuantity::Luminance, area, two_sided);
    physical_row(u, &tip, intensity, primary, secondary)
}

/// A number with a few significant digits and thousands separators ("117,965", "0.0036").
pub fn format_number(v: f32) -> String {
    if !v.is_finite() {
        return "—".into();
    }
    let a = v.abs();
    if a >= 1000.0 {
        let n = v.round() as i64;
        let digits = n.unsigned_abs().to_string();
        let mut out = String::new();
        for (i, ch) in digits.chars().enumerate() {
            if i > 0 && (digits.len() - i).is_multiple_of(3) {
                out.push(',');
            }
            out.push(ch);
        }
        if n < 0 {
            out.insert(0, '-');
        }
        out
    } else if a >= 10.0 {
        format!("{v:.1}")
    } else if a >= 0.1 || a == 0.0 {
        format!("{v:.2}")
    } else {
        format!("{v:.4}")
    }
}

/// Parses a number typed into a light field: thousands separators and spaces are ignored
/// and a `k` or `M` suffix multiplies ("2,500", "1.5k", "3M").
pub fn parse_number(text: &str) -> Option<f64> {
    let t: String = text
        .chars()
        .filter(|c| !c.is_whitespace() && *c != ',' && *c != '_')
        .collect();
    let t = t.trim_end_matches(|c: char| c.is_alphabetic() && c != 'k' && c != 'K' && c != 'M');
    let (digits, scale) = match t.chars().last() {
        Some('k' | 'K') => (&t[..t.len() - 1], 1e3),
        Some('M') => (&t[..t.len() - 1], 1e6),
        _ => (t, 1.0),
    };
    let v = digits.parse::<f64>().ok()? * scale;
    v.is_finite().then_some(v)
}

/// The narrowest room (points) the readings beside an intensity field are drawn in; with
/// less they are only in the unit button's tooltip.
const READINGS_MIN_WIDTH: f32 = 36.0;

/// A light intensity row (stored in Ember units) showing and taking lux for a directional
/// light, lumens for a point or spot light. Returns true when the value changed.
pub fn intensity_row(u: &mut Ui, quantity: LightQuantity, intensity: &mut f32) -> bool {
    let (primary, secondary) = readings(quantity, 1.0, false);
    physical_row(u, quantity.tip(), intensity, primary, secondary)
}

/// An intensity row taking `primary` (or Ember units, by preference) and showing the other
/// readings next to it.
fn physical_row(
    u: &mut Ui,
    tip: &str,
    intensity: &mut f32,
    primary: Reading,
    secondary: Option<Reading>,
) -> bool {
    // The Simple view types Ember units only, without the physical readings.
    let simple = super::simple_mode::is_simple(u.ctx());
    let ember = ember_pref(u) || simple;
    let primary = if primary.factor.is_finite() && primary.factor > 0.0 {
        primary
    } else {
        Reading {
            factor: 1.0,
            ..primary
        }
    };
    row_with_tip(u, "Intensity", Some(tip), |u| {
        let mut changed = false;
        if ember {
            // The unit is part of the value ("4.86 Ember"), so the switch
            // button next to it never reads as the value's unit.
            let mut shown = *intensity;
            if widgets::number(
                u,
                egui::DragValue::new(&mut shown)
                    .speed(0.05)
                    .range(0.0..=1e6)
                    .clamp_existing_to_range(false)
                    .custom_formatter(|v, _| format!("{} Ember", format_number(v as f32)))
                    .custom_parser(parse_number),
            )
            .changed()
                && shown.is_finite()
            {
                *intensity = shown.max(0.0);
                changed = true;
            }
        } else {
            let mut shown = primary.of(*intensity);
            let speed = (shown.abs() * 0.01).max(0.01);
            let unit = primary.unit;
            if widgets::number(
                u,
                egui::DragValue::new(&mut shown)
                    .speed(speed)
                    .range(0.0..=primary.of(1e6))
                    .clamp_existing_to_range(false)
                    .custom_formatter(move |v, _| format!("{} {unit}", format_number(v as f32)))
                    .custom_parser(parse_number),
            )
            .changed()
                && shown.is_finite()
            {
                *intensity = lookdev::intensity_from_physical(shown.max(0.0) / primary.factor);
                changed = true;
            }
        }
        if simple {
            return changed;
        }
        let text = side_text(primary, secondary, *intensity, ember);
        // A laptop's column with a large value has no room for the unit's name: the
        // arrow alone (its tooltip names the unit it switches to).
        let full = unit_switch_label(ember, primary.unit);
        let needed = u.fonts_mut(|f| {
            f.layout_no_wrap(
                full.clone(),
                egui::TextStyle::Small.resolve(u.style()),
                PALETTE.text,
            )
            .size()
            .x
        }) + 2.0 * u.spacing().button_padding.x
            + u.spacing().item_spacing.x
            + 6.0;
        let roomy = u.available_width() >= needed.max(SWITCH_LABEL_MIN_WIDTH);
        let button = if roomy {
            full
        } else {
            super::icons::ARROWS_LEFT_RIGHT.to_string()
        };
        let tip = if ember {
            "Switch to physical units: type lux for a sun, lumens for lamps and panels"
        } else {
            "Switch to Ember units: type what the scene file stores"
        };
        if u.small_button(button)
            .on_hover_text(format!("{tip}\n\n{text}"))
            .clicked()
        {
            u.data_mut(|d| d.insert_temp(egui::Id::unique(TOGGLE_ID), true));
        }
        // Last, so a narrow panel shortens the readings rather than pushing the unit
        // button out of view; with no room left for a few characters (a large value in a
        // laptop's column) they stay in the button's tooltip instead of widening the
        // panel past its edge.
        if roomy && u.available_width() >= READINGS_MIN_WIDTH {
            u.add(
                egui::Label::new(RichText::new(&text).small().color(PALETTE.text_faint)).truncate(),
            )
            .on_hover_text(text);
        }
        changed
    })
}

/// The room an intensity row needs left for its unit button to name the unit it switches
/// to; with less, the button shows only its arrow.
const SWITCH_LABEL_MIN_WIDTH: f32 = 64.0;

/// The text of the button that switches an intensity row's unit: an arrow
/// and the unit it switches *to* (the value shows the current unit), so
/// "4.86 Ember  [⇄ lm]" never reads as 4.86 lumens.
pub fn unit_switch_label(ember_units: bool, physical_unit: &str) -> String {
    let target = if ember_units { physical_unit } else { "Ember" };
    format!("{} {target}", super::icons::ARROWS_LEFT_RIGHT)
}

/// The camera EV100 text of a scene exposure ("EV100 15 · sunny day").
pub fn ev100_label(exposure_ev: f32) -> String {
    let ev100 = lookdev::ev100_of_exposure(exposure_ev);
    let scene = match ev100 {
        x if x >= 14.0 => "sunny day",
        x if x >= 11.0 => "overcast / shade",
        x if x >= 8.0 => "dusk, bright interior",
        x if x >= 5.0 => "interior",
        x if x >= 2.0 => "dim interior, night street",
        _ => "night",
    };
    format!("camera EV100 {ev100:.1} · {scene}")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_unit_button_names_the_unit_it_switches_to() {
        let to_lm = unit_switch_label(true, "lm");
        assert!(
            to_lm.ends_with(" lm") && to_lm.starts_with(super::super::icons::ARROWS_LEFT_RIGHT)
        );
        assert!(unit_switch_label(false, "lm").ends_with(" Ember"));
        assert!(unit_switch_label(true, "lux").ends_with(" lux"));
    }

    #[test]
    fn readings_show_the_other_units() {
        // A sun of 3 Ember units: 117,965 lux.
        assert_eq!(
            other_reading(LightQuantity::Illuminance, 3.0, true),
            "≈ 117,965 lux"
        );
        assert_eq!(
            other_reading(LightQuantity::Illuminance, 3.0, false),
            "3.00 Ember"
        );
        // A lamp of 0.5 units: 19,661 cd, 4π times that in lumens.
        assert_eq!(
            other_reading(LightQuantity::LuminousIntensity, 0.5, true),
            "≈ 247,065 lm · 19,661 cd"
        );
        assert_eq!(
            other_reading(LightQuantity::LuminousIntensity, 0.5, false),
            "19,661 cd · 0.50 Ember"
        );
        let (lm, cd) = readings(LightQuantity::LuminousIntensity, 1.0, false);
        let cd = cd.unwrap();
        assert!((lm.of(1.0) / cd.of(1.0) - LUMENS_PER_CANDELA).abs() < 1e-3);
    }

    #[test]
    fn area_lights_read_in_lumens_and_nits() {
        // A 2 × 1 m panel of 0.5 units (19,661 cd): 9,830 nits, π · 19,661 lumens.
        let area = emitting_area(2.0, 1.0, false, (1.0, 1.0));
        assert_eq!(area, 2.0);
        assert!((nits_of(0.5, area) - 9830.4).abs() < 0.5);
        assert!((lumens_of(0.5, false) - 61_767.0).abs() < 2.0);
        assert!((lumens_of(0.5, true) - 2.0 * 61_767.0).abs() < 4.0);
        // The row takes lumens (twice as many for a two-sided panel) and shows the nits.
        let (lm, nits) = readings(LightQuantity::Luminance, area, false);
        assert!((lm.of(0.5) - lumens_of(0.5, false)).abs() < 1.0);
        assert_eq!(nits.unwrap().text(0.5), "9,830 nits");
        let (lm2, _) = readings(LightQuantity::Luminance, area, true);
        assert!((lm2.of(0.5) - lumens_of(0.5, true)).abs() < 1.0);
        // A disc is the inscribed ellipse; the entity's scale counts.
        let disc = emitting_area(2.0, 2.0, true, (2.0, 0.5));
        assert!((disc - std::f32::consts::PI * 2.0 * 2.0 / 4.0 * 1.0).abs() < 1e-4);
        // Degenerate sizes never divide by zero.
        assert!(emitting_area(0.0, 1.0, false, (1.0, 1.0)) > 0.0);
        assert!(nits_of(1.0, emitting_area(f32::NAN, 1.0, false, (1.0, 1.0))).is_finite());
    }

    #[test]
    fn typed_numbers_take_separators_units_and_suffixes() {
        assert_eq!(parse_number("2,500"), Some(2500.0));
        assert_eq!(parse_number("2,964,800 lm"), Some(2_964_800.0));
        assert_eq!(parse_number("1.5k"), Some(1500.0));
        assert_eq!(parse_number("3M lm"), Some(3e6));
        assert_eq!(parse_number(" 800 lux "), Some(800.0));
        assert_eq!(parse_number("0.25"), Some(0.25));
        assert_eq!(parse_number("lots"), None);
        assert_eq!(parse_number(""), None);
        assert_eq!(parse_number("inf"), None);
        // What the field shows parses back to (about) the same value.
        let shown = format!("{} lm", format_number(2_964_812.0));
        assert_eq!(parse_number(&shown), Some(2_964_812.0));
    }

    #[test]
    fn numbers_are_readable() {
        assert_eq!(format_number(1_234_567.0), "1,234,567");
        assert_eq!(format_number(-4500.0), "-4,500");
        assert_eq!(format_number(12.34), "12.3");
        assert_eq!(format_number(0.5), "0.50");
        assert_eq!(format_number(0.0), "0.00");
        assert_eq!(format_number(0.0036), "0.0036");
        assert_eq!(format_number(f32::NAN), "—");
    }

    #[test]
    fn exposure_labels_name_the_camera_ev() {
        assert_eq!(ev100_label(0.0), "camera EV100 15.0 · sunny day");
        assert!(ev100_label(8.0).contains("EV100 7.0"));
        assert!(ev100_label(8.0).contains("interior"));
        assert!(ev100_label(16.0).contains("night"));
    }

    #[test]
    fn unit_toggle_round_trips_through_memory() {
        let ctx = egui::Context::default();
        let mut ember = false;
        sync_pref(&ctx, &mut ember);
        assert!(!ember);
        ctx.data_mut(|d| d.insert_temp(egui::Id::unique(TOGGLE_ID), true));
        sync_pref(&ctx, &mut ember);
        assert!(ember, "a row's click flips the preference");
        sync_pref(&ctx, &mut ember);
        assert!(ember, "only once");
        assert_eq!(
            ctx.data(|d| d.get_temp::<bool>(egui::Id::unique(PREF_ID))),
            Some(true)
        );
    }
}
