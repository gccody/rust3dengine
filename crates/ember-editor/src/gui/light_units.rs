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
//! The rows live in the inspector's component bodies, which do not see the preferences; the
//! current choice is mirrored into egui memory each frame by [`sync_pref`] and a click on a
//! row's unit button is handed back the same way.

use egui::{RichText, Ui};
use ember_runtime::core::lookdev;
use ember_runtime::core::scene::EnvironmentSettings;

use super::theme::PALETTE;
use super::widgets::{self, row_with_tip};

/// What kind of quantity a light's intensity is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LightQuantity {
    /// Illuminance (directional lights), physical unit lux.
    Illuminance,
    /// Luminous intensity (point and spot lights), physical unit candela.
    LuminousIntensity,
}

impl LightQuantity {
    /// The physical unit symbol.
    pub fn unit(self) -> &'static str {
        match self {
            Self::Illuminance => "lux",
            Self::LuminousIntensity => "cd",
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
    if physical {
        format!("= {} Ember", format_number(intensity))
    } else {
        format!(
            "≈ {} {}",
            format_number(lookdev::physical_from_intensity(intensity)),
            quantity.unit()
        )
    }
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
    let physical = physical_pref(u);
    row_with_tip(u, "Intensity", Some(quantity.tip()), |u| {
        let mut changed = false;
        if physical {
            let mut shown = lookdev::physical_from_intensity(*intensity);
            let speed = (shown.abs() * 0.01).max(0.01);
            if u.add(
                egui::DragValue::new(&mut shown)
                    .speed(speed)
                    .range(0.0..=lookdev::physical_from_intensity(1e6))
                    .suffix(format!(" {}", quantity.unit())),
            )
            .changed()
                && shown.is_finite()
            {
                *intensity = lookdev::intensity_from_physical(shown.max(0.0));
                changed = true;
            }
        } else {
            changed |= widgets::drag_f32(u, intensity, 0.05, 0.0..=1e6).changed();
        }
        u.label(
            RichText::new(other_reading(quantity, *intensity, physical))
                .small()
                .color(PALETTE.text_faint),
        );
        let button = if physical { "Ember" } else { quantity.unit() };
        if u.small_button(button)
            .on_hover_text(if physical {
                "Type Ember units instead"
            } else {
                "Type physical units (lux / candela) instead"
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

/// The scene exposure row (stops). Returns true when it changed.
pub fn exposure_row(u: &mut Ui, env: &mut EnvironmentSettings) -> bool {
    let mut changed = false;
    if env.migrate_legacy_exposure().is_some() {
        changed = true;
    }
    changed |= row_with_tip(
        u,
        "Exposure",
        Some(
            "Image brightness in stops (EV) before tone mapping: +1 doubles it, −1 halves it. 0 EV is a camera at EV100 15 (sunny day), the reference Ember's light units are scaled to; interiors lit by real-world lamps need about +8 EV. Camera exposure compensation and color grading add to this value.",
        ),
        |u| {
            u.spacing_mut().slider_width = (u.available_width() - 80.0).max(40.0);
            let r = u.add(
                egui::Slider::new(
                    &mut env.exposure_ev,
                    -lookdev::MAX_EXPOSURE_EV..=lookdev::MAX_EXPOSURE_EV,
                )
                .clamping(egui::SliderClamping::Always)
                .suffix(" EV")
                .max_decimals(2),
            );
            r.changed()
        },
    );
    widgets::hint(u, &ev100_label(env.exposure_ev));
    changed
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
