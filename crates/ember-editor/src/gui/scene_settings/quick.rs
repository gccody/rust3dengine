//! Quick setup: the four settings a beginner reaches for first (the sky,
//! the time of day, fog and brightness) at the top of Scene Settings.
//!
//! Each row drives the real settings, not a copy: the sky menu applies a
//! [`SkyPreset`] (sky, exposure and sun in one step, the same as the Sky
//! section's preset buttons), the time of day turns the scene's sun along
//! the path of [`crate::core::sky_presets::time_of_day_sun`] (the physical
//! sky follows the sun), Fog switches the Fog section and Brightness is the
//! Exposure section's value. So the card owns no settings of its own and
//! the sections below always show what it changed; it has no reset or copy
//! menu.

use egui::Ui;
use ember_runtime::core::lookdev::MAX_EXPOSURE_EV;

use super::super::icons;
use super::super::prop_rows;
use super::super::widgets;
use super::section::{PanelAction, Section, SectionCtx};
use crate::core::SkyPreset;
use crate::core::sky_presets::{
    clock_text, matching_preset, sun_direction, sun_rotation, time_of_day_of, time_of_day_sun,
};

/// The Sky menu's entry for a sky no preset matches.
const CUSTOM: &str = "Custom";

fn body(u: &mut Ui, ctx: &mut SectionCtx<'_, '_>) -> bool {
    let mut c = false;
    let env = &mut ctx.settings.environment;
    let d = &ctx.defaults.environment;

    // Sky: a preset menu; "Custom" while the sky is anything else.
    let elevation = ctx
        .sun
        .as_deref()
        .map(|s| sun_direction(s.parent_rotation * s.transform.rotation).0);
    let current = matching_preset(env, elevation);
    let mut names: Vec<&str> = SkyPreset::ALL.iter().map(|p| p.label()).collect();
    if current.is_none() {
        names.push(CUSTOM);
    }
    let mut idx = current
        .and_then(|p| SkyPreset::ALL.iter().position(|q| *q == p))
        .unwrap_or(names.len() - 1);
    let before = idx;
    widgets::row_with_tip(
        u,
        "Sky",
        Some(
            "A lighting mood: sets the sky, the brightness and the sun together (one undo step). Fine-tune them in the Sky, Sun and Exposure sections below.",
        ),
        |u| widgets::combo(u, "quick_sky", &mut idx, &names),
    );
    if idx != before
        && let Some(p) = SkyPreset::ALL.get(idx)
    {
        ctx.actions.push(PanelAction::SkyPreset(*p));
    }

    // Time of day: the sun's place on a simple sun path.
    match ctx.sun.as_deref_mut() {
        Some(sun) => {
            let world = sun.parent_rotation * sun.transform.rotation;
            let (e, a) = sun_direction(world);
            let mut hours = time_of_day_of(e, a);
            let changed = widgets::row_with_tip(
                u,
                "Time of day",
                Some(
                    "Moves the sun: it rises in the east at 6:00, is highest at noon and sets in the west at 18:00; at night it is below the horizon and the sky shows moonlight and stars. The sky's colours follow.",
                ),
                |u| {
                    u.spacing_mut().slider_width = (u.available_width() - 64.0).max(40.0);
                    widgets::add_slider(
                        u,
                        egui::Slider::new(&mut hours, 0.0..=24.0)
                            .custom_formatter(|h, _| clock_text(h as f32))
                            .custom_parser(parse_clock),
                    )
                    .changed()
                },
            );
            if env.physical_sky.is_none() || env.hdri.is_some() {
                widgets::hint(
                    u,
                    "This sky does not change with the time of day; the sky presets Day, Sunset, Night and Overcast do.",
                );
            }
            if changed && hours.is_finite() {
                let (e, a) = time_of_day_sun(hours);
                let local = (sun.parent_rotation.inverse() * sun_rotation(e, a)).normalize();
                if local.is_finite() {
                    sun.transform.rotation = local;
                    prop_rows::note_changed_row(u.ctx(), "Time of day");
                    c = true;
                }
            }
        }
        None => {
            widgets::row_with_tip(
                u,
                "Time of day",
                Some("The time of day moves the scene's sun; this scene has none yet."),
                |u| {
                    if widgets::icon_text_button(u, icons::SUN, "Create sun").clicked() {
                        ctx.actions.push(PanelAction::CreateSun);
                    }
                },
            );
        }
    }

    // Fog on or off (the Fog section has the rest).
    c |= prop_rows::toggle(
        u,
        "Fog",
        "Haze that fades distant objects into the sky colour. Its colour and distance are in the Fog section below.",
        &mut env.fog.enabled,
        d.fog.enabled,
    );

    // Brightness: the scene exposure.
    c |= prop_rows::slider_typed(
        u,
        "Brightness",
        "How bright the whole picture is, in stops: +1 is twice as bright, −1 half. The same value as Exposure in the Exposure section; night scenes usually need about +2.",
        &mut env.exposure_ev,
        d.exposure_ev,
        -4.0..=4.0,
        -MAX_EXPOSURE_EV..=MAX_EXPOSURE_EV,
        " EV",
    );
    c
}

/// Reads "14:30", "14.5" or "7" as hours.
fn parse_clock(text: &str) -> Option<f64> {
    let t = text.trim();
    let hours = match t.split_once(':') {
        Some((h, m)) => {
            let h: f64 = h.trim().parse().ok()?;
            let m: f64 = m.trim().parse().ok()?;
            (0.0..60.0).contains(&m).then_some(h + m / 60.0)?
        }
        None => t.parse().ok()?,
    };
    (hours.is_finite() && (0.0..=24.0).contains(&hours)).then_some(hours)
}

/// The section.
pub const SECTION: Section = Section {
    id: "quick",
    title: "Quick setup",
    icon: icons::SPARKLE,
    keywords: "simple beginner quick sky preset mood time of day clock hour sunrise sunset noon night sun fog haze brightness exposure",
    owns: &[],
    enabled: None,
    default_open: true,
    body,
};

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn clock_times_parse_with_or_without_minutes() {
        assert_eq!(parse_clock("14:30"), Some(14.5));
        assert_eq!(parse_clock(" 7 "), Some(7.0));
        assert_eq!(parse_clock("6.25"), Some(6.25));
        assert_eq!(parse_clock("25:00"), None);
        assert_eq!(parse_clock("12:75"), None);
        assert_eq!(parse_clock("noon"), None);
        assert_eq!(parse_clock("NaN"), None);
    }
}
