//! Exposure: the camera exposure in stops (with the equivalent camera EV100
//! and the light-unit reference), eye adaptation with absolute camera EV100
//! limits, and the exposure meter.
//!
//! A technical artist turned auto exposure on in a night scene and got
//! daylight: the limits were relative numbers ("−5 EV to +5 EV") whose
//! meaning nobody could guess, and metering a dark scene alone brightens it
//! until it is grey. The limits are now camera EV100 (the scale the
//! Exposure row's readout and a light meter use), turning auto exposure on
//! keeps the camera within two stops of the scene's exposure, and the meter
//! shows what the camera measures: the view's EV100, the camera's, and a
//! histogram with both and the limits marked (Unreal's "HDR (Eye
//! Adaptation)" visualisation). The False colour view shows the same in the
//! image.

use egui::{Color32, Rect, Sense, Stroke, Ui, pos2, vec2};
use ember_runtime::core::lookdev::{self, AutoExposureSettings, MAX_EXPOSURE_EV};
use ember_runtime::render::ExposureReading;

use super::super::icons;
use super::super::light_units;
use super::super::prop_rows::{self, subheading};
use super::super::theme::PALETTE;
use super::super::widgets;
use super::section::{PanelAction, Section, SectionCtx};

/// Where the app leaves the viewport's latest exposure reading for the card.
pub fn reading_id() -> egui::Id {
    egui::Id::unique("scene_settings_exposure_reading")
}

/// The exposure the scene view is drawn with, in stops: the fixed exposure, and with
/// auto exposure on where eye adaptation has taken the camera (from the viewport's latest
/// reading; the fixed exposure until one arrived). What tools that explain brightness
/// (the particle emitter's exposure hint) should quote.
pub fn applied_exposure_ev(
    ctx: &egui::Context,
    env: &ember_runtime::core::scene::EnvironmentSettings,
) -> f32 {
    let fixed = env.effective_exposure_ev();
    if !env.auto_exposure.enabled {
        return fixed;
    }
    let reading: Option<ExposureReading> = ctx.data(|d| d.get_temp(reading_id()));
    reading
        .map(|r| lookdev::REFERENCE_EV100 - r.camera_ev100)
        .filter(|ev| ev.is_finite())
        .unwrap_or(fixed)
}

/// Where the card asks for metering (the frame number it was last drawn in).
pub fn wanted_id() -> egui::Id {
    egui::Id::unique("scene_settings_exposure_wanted")
}

/// Whether the Exposure card was drawn in the last couple of frames (the
/// viewport then runs the exposure meter).
pub fn metering_wanted(ctx: &egui::Context) -> bool {
    let now = ctx.cumulative_frame_nr();
    ctx.data(|d| d.get_temp::<u64>(wanted_id()))
        .is_some_and(|f| now.saturating_sub(f) <= 2)
}

/// Turning auto exposure on with the stock limits centres them on the
/// scene's exposure (see [`AutoExposureSettings::around`]); limits the user
/// set are kept.
pub fn enable_auto_exposure(a: &mut AutoExposureSettings, scene_exposure_ev: f32) {
    let d = AutoExposureSettings::default();
    if a.min_ev100 == d.min_ev100 && a.max_ev100 == d.max_ev100 {
        *a = a.around(scene_exposure_ev);
    }
    a.enabled = true;
}

/// The camera EV100 range of the histogram.
const HIST_RANGE: (f32, f32) = (-2.0, 22.0);

fn body(u: &mut Ui, ctx: &mut SectionCtx<'_, '_>) -> bool {
    let frame = u.ctx().cumulative_frame_nr();
    u.ctx().data_mut(|d| d.insert_temp(wanted_id(), frame));
    let d = &ctx.defaults.environment;
    let env = &mut ctx.settings.environment;
    let auto_on = env.auto_exposure.enabled;
    // Legacy exposure multipliers are migrated where settings enter the
    // editor (scene load, RPC, paste), never by drawing this row.
    let mut c = prop_rows::slider(
        u,
        "Exposure",
        "Image brightness in stops before tone mapping: +1 doubles it, −1 halves it. 0 EV is a camera at EV100 15 (a sunny day), the reference Ember's light units use; interiors lit by real-world lamps need about +8 EV. Grading's exposure offset and a camera's compensation add to it. With auto exposure on, this is an exposure compensation on top of what the camera metered.",
        &mut env.exposure_ev,
        d.exposure_ev,
        -MAX_EXPOSURE_EV..=MAX_EXPOSURE_EV,
        " EV",
    );
    if auto_on {
        widgets::hint(
            u,
            &format!(
                "Auto exposure: a compensation of {:+.1} EV on the metered exposure",
                env.exposure_ev
            ),
        );
    } else {
        widgets::hint(u, &light_units::ev100_label(env.exposure_ev));
    }
    subheading(u, "Eye adaptation");
    let scene_ev = env.exposure_ev + env.grading.exposure_compensation;
    let a = &mut env.auto_exposure;
    let da = &d.auto_exposure;
    let mut on = a.enabled;
    if prop_rows::toggle(
        u,
        "Auto exposure",
        "Adapt the exposure to the view's brightness over time, like an eye entering a dark room, within the camera EV100 limits below. Turning it on puts the limits two stops either side of the scene's exposure, so a night stays a night.",
        &mut on,
        da.enabled,
    ) {
        if on {
            enable_auto_exposure(a, scene_ev);
        } else {
            a.enabled = false;
        }
        c = true;
    }
    u.add_enabled_ui(a.enabled, |u| {
        c |= prop_rows::min_max(
            u,
            "Camera EV100 limits",
            "The camera exposure auto exposure may reach, in EV100 (the scale of a light meter: 15 a sunny day, 12 overcast, 9 a bright interior, 6 an office, 3 a lit street at night, 0 a candle-lit room, −2 moonlight). The lower limit is how far it brightens a dark view, the upper how far it darkens a bright one; equal limits fix the exposure.",
            &mut a.min_ev100,
            &mut a.max_ev100,
            (da.min_ev100, da.max_ev100),
            -10.0..=30.0,
            " EV100",
        );
        let camera = lookdev::ev100_of_exposure(scene_ev);
        widgets::hint(
            u,
            &format!(
                "From the scene's camera EV100 {camera:.1}: brightens by up to {:.1} stops, darkens by up to {:.1}.",
                (camera - a.min_ev100).max(0.0),
                (a.max_ev100 - camera).max(0.0),
            ),
        );
        if widgets::icon_text_button(u, icons::CROSSHAIR, "Centre on the scene's exposure")
            .on_hover_text("Put the limits two stops either side of the scene's exposure")
            .clicked()
        {
            *a = a.around(scene_ev);
            c = true;
        }
        c |= prop_rows::slider(
            u,
            "Speed to bright",
            "How fast the exposure adapts when the scene gets brighter (per second).",
            &mut a.speed_up,
            da.speed_up,
            0.0..=20.0,
            "/s",
        );
        c |= prop_rows::slider(
            u,
            "Speed to dark",
            "How fast the exposure adapts when the scene gets darker (per second; eyes adapt to darkness slowly).",
            &mut a.speed_down,
            da.speed_down,
            0.0..=20.0,
            "/s",
        );
    });
    subheading(u, "Meter");
    let reading: Option<ExposureReading> = u.ctx().data(|d| d.get_temp(reading_id()));
    let limits = env
        .auto_exposure
        .enabled
        .then_some((env.auto_exposure.min_ev100, env.auto_exposure.max_ev100));
    match &reading {
        Some(r) => {
            widgets::hint(u, &meter_text(r));
            histogram(u, r, limits);
        }
        None => widgets::hint(
            u,
            "The meter reads the Scene view's image: open a Scene view to see the view's EV100 and its histogram.",
        ),
    }
    if widgets::icon_text_button(u, icons::PALETTE, "False colour view")
        .on_hover_text("Show the Scene view in false colour: each pixel's exposure in stops from middle grey (green), cold below, warm above, red clipping. Click again to go back to the lit view.")
        .clicked()
    {
        ctx.actions.push(PanelAction::ToggleDebugView(
            ember_runtime::renderer::DebugView::FalseColor,
        ));
    }
    c
}

/// The meter's line: the view's EV100, the camera's, and the difference.
pub fn meter_text(r: &ExposureReading) -> String {
    let over = r.stops_over();
    let verdict = if over.abs() < 0.25 {
        "as metered".to_string()
    } else if over > 0.0 {
        format!("{over:.1} stops brighter than metered")
    } else {
        format!("{:.1} stops darker than metered", -over)
    };
    let mut text = format!(
        "View: EV100 {:.1} · camera: EV100 {:.1} ({verdict})",
        r.scene_ev100, r.camera_ev100
    );
    if let Some(t) = r.target_ev100
        && (t - r.camera_ev100).abs() >= 0.1
    {
        text.push_str(&format!(" · adapting to EV100 {t:.1}"));
    }
    text
}

/// The x of camera EV100 `ev` in `rect` (the histogram's scale, see [`HIST_RANGE`]).
fn x_of(rect: Rect, ev: f32) -> f32 {
    let t = ((ev - HIST_RANGE.0) / (HIST_RANGE.1 - HIST_RANGE.0)).clamp(0.0, 1.0);
    rect.left() + t * rect.width()
}

/// The histogram of the view's luminance on the EV100 scale, darkest left,
/// with the camera's exposure (white line), its auto exposure limits
/// (shaded outside them) and the scale's landmarks.
fn histogram(u: &mut Ui, r: &ExposureReading, limits: Option<(f32, f32)>) {
    let width = u.available_width().clamp(120.0, 420.0);
    let (rect, response) = u.allocate_exact_size(vec2(width, 64.0), Sense::hover());
    let p = u.painter_at(rect.expand(1.0));
    p.rect_filled(rect, 3.0, PALETTE.bg_raised);
    let peak = r.histogram.iter().copied().fold(0.0f32, f32::max).max(1e-6);
    let plot = Rect::from_min_max(rect.min, pos2(rect.max.x, rect.max.y - 12.0));
    if let Some((lo, hi)) = limits {
        let shade = Color32::from_black_alpha(90);
        p.rect_filled(
            Rect::from_min_max(plot.min, pos2(x_of(plot, lo), plot.max.y)),
            0.0,
            shade,
        );
        p.rect_filled(
            Rect::from_min_max(pos2(x_of(plot, hi), plot.min.y), plot.max),
            0.0,
            shade,
        );
    }
    for (i, share) in r.histogram.iter().enumerate() {
        let ev = ExposureReading::bin_ev100(i);
        let half = 0.25;
        let (x0, x1) = (x_of(plot, ev - half), x_of(plot, ev + half));
        if x1 <= x0 {
            continue;
        }
        let h = (share / peak).sqrt() * plot.height();
        p.rect_filled(
            Rect::from_min_max(pos2(x0, plot.max.y - h), pos2(x1.max(x0 + 1.0), plot.max.y)),
            0.0,
            PALETTE.text_dim,
        );
    }
    // The camera: pixels at its EV100 render as middle grey.
    let cx = x_of(plot, r.camera_ev100);
    p.line_segment(
        [pos2(cx, plot.min.y), pos2(cx, plot.max.y)],
        Stroke::new(2.0, Color32::WHITE),
    );
    let sx = x_of(plot, r.scene_ev100);
    p.line_segment(
        [pos2(sx, plot.min.y), pos2(sx, plot.max.y)],
        Stroke::new(1.0, PALETTE.accent),
    );
    for ev in [0, 5, 10, 15, 20] {
        let x = x_of(plot, ev as f32);
        p.text(
            pos2(x, rect.max.y),
            egui::Align2::CENTER_BOTTOM,
            ev.to_string(),
            egui::FontId::proportional(9.0),
            PALETTE.text_faint,
        );
    }
    response.on_hover_text(
        "The view's luminance on the camera EV100 scale (each bar: the share of the view a camera at that EV100 would expose as middle grey). White line: the camera's exposure; orange: the view's average; shaded: outside the auto exposure limits. Bars right of the white line render brighter than middle grey.",
    );
}

/// The section.
pub const SECTION: Section = Section {
    id: "exposure",
    title: "Exposure",
    icon: icons::CAMERA,
    keywords: "post-processing postprocessing ev ev100 stops brightness auto exposure eye adaptation metering meter histogram false colour color limits range speed camera compensation",
    owns: &["environment.exposure_ev", "environment.auto_exposure"],
    enabled: None,
    default_open: true,
    body,
};

#[cfg(test)]
mod tests {
    use super::*;

    /// The exposure tools quote is the fixed one, or with auto exposure on the camera's
    /// adapted one once the viewport reported it.
    #[test]
    fn the_applied_exposure_follows_eye_adaptation() {
        let ctx = egui::Context::default();
        let mut env = ember_runtime::core::scene::EnvironmentSettings {
            exposure_ev: 2.0,
            ..Default::default()
        };
        assert_eq!(applied_exposure_ev(&ctx, &env), 2.0);
        env.auto_exposure.enabled = true;
        assert_eq!(applied_exposure_ev(&ctx, &env), 2.0, "no reading yet");
        let reading = ExposureReading {
            scene_ev100: 4.0,
            camera_ev100: lookdev::REFERENCE_EV100 - 7.5,
            target_ev100: None,
            histogram: Vec::new(),
        };
        ctx.data_mut(|d| d.insert_temp(reading_id(), reading));
        assert!((applied_exposure_ev(&ctx, &env) - 7.5).abs() < 1e-4);
        env.auto_exposure.enabled = false;
        assert_eq!(
            applied_exposure_ev(&ctx, &env),
            2.0,
            "a stale reading is ignored"
        );
    }

    #[test]
    fn turning_auto_exposure_on_keeps_a_night_dark() {
        // Night: exposure +2 (camera EV100 13). The stock limits would let
        // the camera reach EV100 10, eight times brighter than the night;
        // switching on centres them on the night instead.
        let mut a = AutoExposureSettings::default();
        enable_auto_exposure(&mut a, 2.0);
        assert!(a.enabled);
        assert_eq!((a.min_ev100, a.max_ev100), (11.0, 15.0));
        // Limits the user chose are kept.
        let mut custom = AutoExposureSettings {
            min_ev100: 4.0,
            max_ev100: 9.0,
            ..AutoExposureSettings::default()
        };
        enable_auto_exposure(&mut custom, 2.0);
        assert_eq!((custom.min_ev100, custom.max_ev100), (4.0, 9.0));
    }

    #[test]
    fn the_meter_says_how_the_camera_compares_with_the_view() {
        let r = ExposureReading {
            scene_ev100: 9.0,
            camera_ev100: 13.0,
            target_ev100: None,
            histogram: vec![0.0; 64],
        };
        assert_eq!(
            meter_text(&r),
            "View: EV100 9.0 · camera: EV100 13.0 (4.0 stops darker than metered)"
        );
        let adapting = ExposureReading {
            scene_ev100: 9.0,
            camera_ev100: 10.0,
            target_ev100: Some(11.0),
            histogram: vec![],
        };
        assert!(meter_text(&adapting).contains("1.0 stops darker than metered"));
        assert!(meter_text(&adapting).ends_with("adapting to EV100 11.0"));
    }
}
