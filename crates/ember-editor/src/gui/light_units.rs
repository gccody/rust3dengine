//! Light intensity and exposure fields with their units.
//!
//! Users asked what a light's "3" means and why exposure was a multiplier in one panel and
//! stops (EV) in another. Ember's light units are physical units scaled to a fixed exposure
//! reference ([`lookdev::REFERENCE_EV100`]): a directional light's intensity is an
//! illuminance and a point or spot light's a luminous intensity, each unit worth
//! [`lookdev::PHYSICAL_PER_UNIT`] lux or candela, and scene exposure is in stops where 0 is a
//! camera at EV100 15. These rows show both readings (Ember units and lux/candela), let the
//! user type in either (a preference, toggled right on the row), and show exposure in EV
//! together with the equivalent camera EV100.
//!
//! Area lights store a luminous intensity too (straight in front of the panel, so a far
//! panel and a point light of the same value light a wall alike), but an emitting surface
//! is measured by its **luminance** in nits (cd/m²: how bright the panel itself looks, the
//! unit Unreal's rect lights and photometric data sheets use) and its total output in
//! **lumens**. Their rows show and take nits, with the lumens in the tooltip, computed for
//! the panel's size as it is in the scene.
//!
//! The rows live in the inspector's component bodies, which do not see the preferences; the
//! current choice is mirrored into egui memory each frame by [`sync_pref`] and a click on a
//! row's unit button is handed back the same way.

use egui::{RichText, Ui};
use ember_runtime::core::lookdev;

use super::theme::PALETTE;
use super::widgets::{self, row_with_tip};

/// What kind of quantity a light's intensity is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LightQuantity {
    /// Illuminance (directional lights), physical unit lux.
    Illuminance,
    /// Luminous intensity (point and spot lights), physical unit candela.
    LuminousIntensity,
    /// Luminance of an emitting surface (area lights), physical unit nit (cd/m²).
    Luminance,
}

impl LightQuantity {
    /// The physical unit symbol.
    pub fn unit(self) -> &'static str {
        match self {
            Self::Illuminance => "lux",
            Self::LuminousIntensity => "cd",
            Self::Luminance => "nits",
        }
    }

    /// The row tooltip.
    pub fn tip(self) -> &'static str {
        match self {
            Self::Illuminance => {
                "Illuminance on a surface facing the light. 1 Ember unit = 39,322 lux; the default sun (3) is about 118,000 lux. At exposure 0 EV (camera EV100 15, a sunny day) a sun of 3 looks right. Click the unit button to type lux directly."
            }
            Self::LuminousIntensity => {
                "Luminous intensity: the illuminance at distance d is intensity / d². 1 Ember unit = 39,322 cd. Real lamps (a 100 W bulb is about 140 cd, 0.0036 units) need a higher scene exposure, as a camera indoors would (about +8 EV). Click the unit button to type candela directly."
            }
            Self::Luminance => {
                "Brightness of the panel: stored as the luminous intensity straight in front of it (1 Ember unit = 39,322 cd), shown as the luminance of its surface in nits (cd/m²) for its current size, so resizing the panel keeps its output and changes the nits. An office ceiling panel is about 5,000 nits, a TV 500, an overcast sky 2,000-8,000. Click the unit button to type nits directly."
            }
        }
    }
}

const PREF_ID: &str = "ember_physical_light_units";
const TOGGLE_ID: &str = "ember_physical_light_units_toggle";

/// Mirrors the "show lux/candela" preference into egui memory for this frame's rows and
/// applies a toggle requested by a row last frame. Call once per frame before drawing.
pub fn sync_pref(ctx: &egui::Context, physical: &mut bool) {
    let toggled = ctx.data_mut(|d| d.remove_temp::<bool>(egui::Id::unique(TOGGLE_ID)));
    if toggled == Some(true) {
        *physical = !*physical;
    }
    let value = *physical;
    ctx.data_mut(|d| d.insert_temp(egui::Id::unique(PREF_ID), value));
}

fn physical_pref(u: &Ui) -> bool {
    u.data(|d| d.get_temp::<bool>(egui::Id::unique(PREF_ID)))
        .unwrap_or(false)
}

/// The text shown next to an intensity: the other unit's reading.
pub fn other_reading(quantity: LightQuantity, intensity: f32, physical: bool) -> String {
    other_reading_scaled(quantity, intensity, physical, 1.0)
}

/// [`other_reading`] with the physical value multiplied by `per_unit` (1 / area for a
/// luminance).
fn other_reading_scaled(
    quantity: LightQuantity,
    intensity: f32,
    physical: bool,
    per_unit: f32,
) -> String {
    if physical {
        format!("= {} Ember", format_number(intensity))
    } else {
        format!(
            "≈ {} {}",
            format_number(lookdev::physical_from_intensity(intensity) * per_unit),
            quantity.unit()
        )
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

/// The intensity row of an area light (stored in Ember units, shown and typed in nits for
/// an emitting surface of `area` m²; the tooltip adds the total lumens). Returns true when
/// the value changed.
pub fn luminance_row(u: &mut Ui, intensity: &mut f32, area: f32, two_sided: bool) -> bool {
    let tip = format!(
        "{}\n\nNow: {} nits over {} m², {} lumens in total.",
        LightQuantity::Luminance.tip(),
        format_number(nits_of(*intensity, area)),
        format_number(area),
        format_number(lumens_of(*intensity, two_sided)),
    );
    physical_row(
        u,
        LightQuantity::Luminance,
        &tip,
        intensity,
        1.0 / area.max(1e-6),
    )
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

/// A light intensity row (stored in Ember units) showing lux/candela as well. Returns true
/// when the value changed.
pub fn intensity_row(u: &mut Ui, quantity: LightQuantity, intensity: &mut f32) -> bool {
    physical_row(u, quantity, quantity.tip(), intensity, 1.0)
}

/// An intensity row whose physical reading is `physical_from_intensity · per_unit` in
/// `quantity`'s unit.
fn physical_row(
    u: &mut Ui,
    quantity: LightQuantity,
    tip: &str,
    intensity: &mut f32,
    per_unit: f32,
) -> bool {
    // The Simple view types Ember units only, without the physical reading.
    let simple = super::simple_mode::is_simple(u.ctx());
    let physical = physical_pref(u) && !simple;
    let per_unit = if per_unit.is_finite() && per_unit > 0.0 {
        per_unit
    } else {
        1.0
    };
    row_with_tip(u, "Intensity", Some(tip), |u| {
        let mut changed = false;
        if physical {
            let mut shown = lookdev::physical_from_intensity(*intensity) * per_unit;
            let speed = (shown.abs() * 0.01).max(0.01);
            if widgets::number(
                u,
                egui::DragValue::new(&mut shown)
                    .speed(speed)
                    .range(0.0..=lookdev::physical_from_intensity(1e6) * per_unit)
                    .clamp_existing_to_range(false)
                    .suffix(format!(" {}", quantity.unit())),
            )
            .changed()
                && shown.is_finite()
            {
                *intensity = lookdev::intensity_from_physical(shown.max(0.0) / per_unit);
                changed = true;
            }
        } else {
            changed |= widgets::drag_f32(u, intensity, 0.05, 0.0..=1e6).changed();
        }
        if simple {
            return changed;
        }
        u.add(
            egui::Label::new(
                RichText::new(other_reading_scaled(
                    quantity, *intensity, physical, per_unit,
                ))
                .small()
                .color(PALETTE.text_faint),
            )
            .truncate(),
        );
        let button = if physical { "Ember" } else { quantity.unit() };
        if u.small_button(button)
            .on_hover_text(if physical {
                "Type Ember units instead"
            } else {
                "Type physical units (lux / candela / nits) instead"
            })
            .clicked()
        {
            u.data_mut(|d| d.insert_temp(egui::Id::unique(TOGGLE_ID), true));
        }
        changed
    })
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
    fn readings_show_the_other_unit() {
        assert_eq!(
            other_reading(LightQuantity::Illuminance, 3.0, false),
            "≈ 117,965 lux"
        );
        assert_eq!(
            other_reading(LightQuantity::LuminousIntensity, 0.5, false),
            "≈ 19,661 cd"
        );
        assert_eq!(
            other_reading(LightQuantity::Illuminance, 3.0, true),
            "= 3.00 Ember"
        );
    }

    #[test]
    fn area_lights_read_in_nits_and_lumens() {
        // A 2 × 1 m panel of 0.5 units (19,661 cd): 9,830 nits, π · 19,661 lumens.
        let area = emitting_area(2.0, 1.0, false, (1.0, 1.0));
        assert_eq!(area, 2.0);
        assert!((nits_of(0.5, area) - 9830.4).abs() < 0.5);
        assert!((lumens_of(0.5, false) - 61_767.0).abs() < 2.0);
        assert!((lumens_of(0.5, true) - 2.0 * 61_767.0).abs() < 4.0);
        // A disc is the inscribed ellipse; the entity's scale counts.
        let disc = emitting_area(2.0, 2.0, true, (2.0, 0.5));
        assert!((disc - std::f32::consts::PI * 2.0 * 2.0 / 4.0 * 1.0).abs() < 1e-4);
        assert_eq!(
            other_reading_scaled(LightQuantity::Luminance, 0.5, false, 1.0 / area),
            "≈ 9,830 nits"
        );
        // Degenerate sizes never divide by zero.
        assert!(emitting_area(0.0, 1.0, false, (1.0, 1.0)) > 0.0);
        assert!(nits_of(1.0, emitting_area(f32::NAN, 1.0, false, (1.0, 1.0))).is_finite());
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
        let mut physical = false;
        sync_pref(&ctx, &mut physical);
        assert!(!physical);
        ctx.data_mut(|d| d.insert_temp(egui::Id::unique(TOGGLE_ID), true));
        sync_pref(&ctx, &mut physical);
        assert!(physical, "a row's click flips the preference");
        sync_pref(&ctx, &mut physical);
        assert!(physical, "only once");
        assert_eq!(
            ctx.data(|d| d.get_temp::<bool>(egui::Id::unique(PREF_ID))),
            Some(true)
        );
    }
}
