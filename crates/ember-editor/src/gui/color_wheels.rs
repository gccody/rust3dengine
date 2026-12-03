//! Lift / gamma / gain colour wheels, the grading control colourists and
//! technical artists expect (DaVinci Resolve, Unreal's post-process volume).
//!
//! Each of the three grading values is an RGB triplet around a neutral value
//! (lift 0, gamma 1, gain 1). Typing three numbers per triplet is how the
//! scene settings used to work, and nobody can see a hue in "1.03, 1.0, 1.0".
//! A wheel splits the triplet into what people actually adjust:
//!
//! * the **colour offset**, the part of the triplet that is not grey, shown
//!   as a puck on a hue disc (direction = hue, distance = strength), and
//! * the **master** value, the grey part, edited with a slider under the
//!   wheel.
//!
//! The split is exact and reversible ([`wheel_of`] and [`rgb_of`]), so the
//! stored numbers stay the ground truth; the exact values are one click away
//! in the "Values" fold below the wheels.

use egui::{Color32, Pos2, RichText, Sense, Stroke, Ui, Vec2};
use ember_runtime::core::glam::{Vec2 as GVec2, Vec3};
use ember_runtime::core::lookdev::ColorGradingSettings;

use super::icons;
use super::theme::PALETTE;
use super::widgets;

/// The range and neutral value of one wheel.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct WheelSpec {
    /// Label under the wheel.
    pub label: &'static str,
    /// Hover explanation.
    pub tip: &'static str,
    /// The value that changes nothing (lift 0, gamma and gain 1).
    pub neutral: f32,
    /// Colour offset at the rim of the disc (per-channel units).
    pub chroma_range: f32,
    /// Allowed master offset from neutral.
    pub master_range: (f32, f32),
    /// Smallest value of any channel (gamma must stay positive).
    pub channel_min: f32,
    /// Largest value of any channel.
    pub channel_max: f32,
}

/// Lift: shadows offset, neutral 0.
pub const LIFT: WheelSpec = WheelSpec {
    label: "Lift",
    tip: "Shadows. The puck tints the darkest tones towards its hue; the slider raises (+) or crushes (−) the blacks. Neutral: 0.",
    neutral: 0.0,
    chroma_range: 0.25,
    master_range: (-0.5, 0.5),
    channel_min: -1.0,
    channel_max: 1.0,
};

/// Gamma: mid-tones power, neutral 1.
pub const GAMMA: WheelSpec = WheelSpec {
    label: "Gamma",
    tip: "Mid-tones. The puck tints the middle tones; the slider brightens (+) or darkens (−) them while black and white stay. Neutral: 1.",
    neutral: 1.0,
    chroma_range: 0.5,
    master_range: (-0.8, 2.0),
    channel_min: 0.05,
    channel_max: 10.0,
};

/// Gain: highlights multiplier, neutral 1.
pub const GAIN: WheelSpec = WheelSpec {
    label: "Gain",
    tip: "Highlights. The puck tints the brightest tones; the slider scales the whole image (+ brighter). Neutral: 1.",
    neutral: 1.0,
    chroma_range: 0.5,
    master_range: (-1.0, 3.0),
    channel_min: 0.0,
    channel_max: 16.0,
};

/// Unit vector of the red hue in the plane perpendicular to grey.
fn e1() -> Vec3 {
    Vec3::new(2.0, -1.0, -1.0) / 6f32.sqrt()
}

/// Second basis vector of that plane (green at 120°, blue at 240°).
fn e2() -> Vec3 {
    Vec3::new(0.0, 1.0, -1.0) / 2f32.sqrt()
}

/// Splits a triplet into its puck position (in units of the wheel's
/// `chroma_range`, so the rim is length 1; may lie outside the disc for
/// values typed by hand) and its master offset from neutral.
pub fn wheel_of(v: Vec3, spec: &WheelSpec) -> (GVec2, f32) {
    let v = if v.is_finite() {
        v
    } else {
        Vec3::splat(spec.neutral)
    };
    let mean = (v.x + v.y + v.z) / 3.0;
    let chroma = v - Vec3::splat(mean);
    let range = spec.chroma_range.max(1e-6);
    (
        GVec2::new(chroma.dot(e1()), chroma.dot(e2())) / range,
        mean - spec.neutral,
    )
}

/// The triplet of a puck position and master offset (the inverse of
/// [`wheel_of`]), each channel clamped to the wheel's channel range.
pub fn rgb_of(puck: GVec2, master: f32, spec: &WheelSpec) -> Vec3 {
    let chroma = (e1() * puck.x + e2() * puck.y) * spec.chroma_range;
    let v = Vec3::splat(spec.neutral + master) + chroma;
    v.clamp(Vec3::splat(spec.channel_min), Vec3::splat(spec.channel_max))
}

/// The display colour of a puck position: its hue at its strength (white in
/// the centre), as drawn on the disc.
pub fn puck_color(puck: GVec2) -> Color32 {
    let r = puck.length().min(1.0);
    let hue = puck.y.atan2(puck.x) / std::f32::consts::TAU;
    let hue = hue.rem_euclid(1.0);
    egui::ecolor::Hsva::new(hue, r, 1.0, 1.0).into()
}

/// Moves a puck by a screen drag of `delta` points on a disc of `radius`
/// points (screen y grows downwards), keeping it inside the disc.
pub fn drag_puck(puck: GVec2, delta: Vec2, radius: f32, fine: bool) -> GVec2 {
    let scale = if fine { 0.2 } else { 1.0 } / radius.max(1.0);
    let p = puck + GVec2::new(delta.x, -delta.y) * scale;
    if p.length() > 1.0 {
        p.normalize_or_zero()
    } else {
        p
    }
}

/// Paints the hue disc.
fn paint_disc(painter: &egui::Painter, center: Pos2, radius: f32) {
    const SEGMENTS: usize = 48;
    const RINGS: usize = 4;
    let mut mesh = egui::Mesh::default();
    mesh.colored_vertex(center, Color32::from_gray(200));
    for ring in 1..=RINGS {
        let r = ring as f32 / RINGS as f32;
        for s in 0..SEGMENTS {
            let a = s as f32 / SEGMENTS as f32 * std::f32::consts::TAU;
            let p = GVec2::new(a.cos(), a.sin()) * r;
            let c = puck_color(p).linear_multiply(0.78);
            mesh.colored_vertex(center + Vec2::new(p.x, -p.y) * radius, c);
        }
    }
    let idx = |ring: usize, s: usize| (1 + (ring - 1) * SEGMENTS + s % SEGMENTS) as u32;
    for s in 0..SEGMENTS {
        mesh.add_triangle(0, idx(1, s), idx(1, s + 1));
    }
    for ring in 1..RINGS {
        for s in 0..SEGMENTS {
            let (a, b) = (idx(ring, s), idx(ring, s + 1));
            let (c, d) = (idx(ring + 1, s), idx(ring + 1, s + 1));
            mesh.add_triangle(a, c, d);
            mesh.add_triangle(a, d, b);
        }
    }
    painter.add(egui::Shape::mesh(mesh));
    painter.circle_stroke(center, radius, Stroke::new(1.0, PALETTE.border));
    // Cross hair through neutral.
    let faint = Stroke::new(1.0, Color32::from_black_alpha(60));
    painter.line_segment(
        [center - Vec2::X * radius, center + Vec2::X * radius],
        faint,
    );
    painter.line_segment(
        [center - Vec2::Y * radius, center + Vec2::Y * radius],
        faint,
    );
}

/// One wheel: disc with a draggable puck (double-click centres it), the
/// master slider and a reset button. Returns true when `v` changed.
pub fn wheel(u: &mut Ui, v: &mut Vec3, spec: &WheelSpec, width: f32) -> bool {
    let (mut puck, mut master) = wheel_of(*v, spec);
    let mut changed = false;
    u.vertical(|u| {
        u.set_width(width);
        let radius = ((width - 8.0) * 0.5).clamp(24.0, 70.0);
        let (rect, resp) = u.allocate_exact_size(
            Vec2::new(width, radius * 2.0 + 6.0),
            Sense::click_and_drag(),
        );
        let center = rect.center();
        let painter = u.painter_at(rect.expand(2.0));
        if u.is_enabled() {
            paint_disc(&painter, center, radius);
        } else {
            painter.circle_filled(center, radius, PALETTE.widget);
        }
        let shown = if puck.length() > 1.0 {
            puck.normalize_or_zero()
        } else {
            puck
        };
        let p = center + Vec2::new(shown.x, -shown.y) * radius;
        painter.circle_filled(p, 5.5, Color32::from_black_alpha(140));
        painter.circle_stroke(p, 5.0, Stroke::new(2.0, Color32::WHITE));
        if resp.dragged() {
            let fine = u.input(|i| i.modifiers.shift);
            let next = drag_puck(shown, resp.drag_delta(), radius, fine);
            if next != shown {
                puck = next;
                changed = true;
            }
        }
        if resp.double_clicked() && puck != GVec2::ZERO {
            puck = GVec2::ZERO;
            changed = true;
        }
        resp.on_hover_text(format!(
            "{}\n\nDrag the puck to tint (Shift: fine), double-click to centre it.\nR {:.3}  G {:.3}  B {:.3}",
            spec.tip, v.x, v.y, v.z
        ));
        u.horizontal(|u| {
            u.spacing_mut().item_spacing.x = 2.0;
            u.label(RichText::new(spec.label).color(PALETTE.text_dim).small());
            let neutral = *v == Vec3::splat(spec.neutral);
            let reset = u
                .add_enabled(
                    !neutral,
                    egui::Button::new(RichText::new(icons::ARROW_COUNTER_CLOCKWISE).size(12.0))
                        .frame(false),
                )
                .on_hover_text(format!("Reset {} to neutral", spec.label));
            if reset.clicked() {
                puck = GVec2::ZERO;
                master = 0.0;
                changed = true;
            }
        });
        // The value box needs about 58 points; narrow wheels show the
        // slider alone (the numbers are under "Values" and in the tooltip),
        // so the three wheels never grow wider than the panel.
        let show_value = width >= 100.0;
        u.spacing_mut().slider_width = if show_value { width - 58.0 } else { width - 4.0 };
        let (lo, hi) = spec.master_range;
        if u
            .add(
                widgets::slider(&mut master, lo..=hi)
                    .max_decimals(2)
                    .show_value(show_value),
            )
            .on_hover_text(format!(
                "{} master: added to all three channels (0 = neutral).",
                spec.label
            ))
            .changed()
        {
            changed = true;
        }
    });
    if changed {
        let next = rgb_of(puck, master, spec);
        if next.is_finite() && next != *v {
            *v = next;
            return true;
        }
    }
    false
}

/// The three wheels side by side, then a fold with the exact numbers.
/// Returns true when lift, gamma or gain changed.
pub fn lift_gamma_gain(
    u: &mut Ui,
    salt: impl std::hash::Hash + std::fmt::Debug,
    g: &mut ColorGradingSettings,
) -> bool {
    let mut c = false;
    let gap = 6.0;
    let width = ((u.available_width() - 2.0 * gap) / 3.0).max(56.0);
    u.horizontal_top(|u| {
        u.spacing_mut().item_spacing.x = gap;
        c |= wheel(u, &mut g.lift, &LIFT, width);
        c |= wheel(u, &mut g.gamma, &GAMMA, width);
        c |= wheel(u, &mut g.gain, &GAIN, width);
    });
    egui::CollapsingHeader::new(RichText::new("Values").color(PALETTE.text_dim).small())
        .id_salt(("lgg_values", salt))
        .show(u, |u| {
            for (spec, v) in [
                (&LIFT, &mut g.lift),
                (&GAMMA, &mut g.gamma),
                (&GAIN, &mut g.gain),
            ] {
                c |= widgets::row_with_tip(u, spec.label, Some(spec.tip), |u| {
                    rgb_fields(u, v, spec)
                });
            }
        });
    c
}

/// Three compact R/G/B number fields, clamped to the wheel's channel range.
fn rgb_fields(u: &mut Ui, v: &mut Vec3, spec: &WheelSpec) -> bool {
    let mut changed = false;
    u.spacing_mut().item_spacing.x = 3.0;
    let w = ((u.available_width() - 3.0 * 14.0 - 12.0) / 3.0).clamp(30.0, 90.0);
    for (i, (name, color)) in [
        ("R", PALETTE.axis_x),
        ("G", PALETTE.axis_y),
        ("B", PALETTE.axis_z),
    ]
    .into_iter()
    .enumerate()
    {
        u.label(RichText::new(name).color(color).small());
        let mut x = v[i];
        if u.add_sized(
            [w, super::theme::ROW_HEIGHT - 2.0],
            egui::DragValue::new(&mut x)
                .speed(0.005)
                .range(spec.channel_min..=spec.channel_max)
                .fixed_decimals(3)
                .update_while_editing(false),
        )
        .changed()
            && x.is_finite()
        {
            v[i] = x;
            changed = true;
        }
    }
    changed
}

#[cfg(test)]
mod tests {
    use super::*;

    fn close(a: Vec3, b: Vec3) -> bool {
        a.abs_diff_eq(b, 1e-5)
    }

    #[test]
    fn neutral_values_sit_in_the_centre() {
        for spec in [LIFT, GAMMA, GAIN] {
            let (p, m) = wheel_of(Vec3::splat(spec.neutral), &spec);
            assert!(p.length() < 1e-6 && m.abs() < 1e-6, "{}", spec.label);
            assert!(close(
                rgb_of(GVec2::ZERO, 0.0, &spec),
                Vec3::splat(spec.neutral)
            ));
        }
    }

    #[test]
    fn the_split_is_reversible() {
        for v in [
            Vec3::new(1.03, 1.0, 1.0),
            Vec3::new(1.2, 0.9, 0.8),
            Vec3::new(0.7, 0.75, 1.1),
        ] {
            for spec in [GAMMA, GAIN] {
                let (p, m) = wheel_of(v, &spec);
                assert!(close(rgb_of(p, m, &spec), v), "{v} {}", spec.label);
            }
        }
        for lift in [Vec3::new(-0.05, 0.0, 0.1), Vec3::new(0.0, 0.0, 0.02)] {
            let (p, m) = wheel_of(lift, &LIFT);
            assert!(close(rgb_of(p, m, &LIFT), lift), "{lift}");
        }
    }

    #[test]
    fn hues_point_where_the_disc_shows_them() {
        // A red-heavy gain points right (0°), green at 120°, blue at 240°.
        let angle = |v: Vec3| {
            let (p, _) = wheel_of(v, &GAIN);
            p.y.atan2(p.x).to_degrees().rem_euclid(360.0)
        };
        assert!(angle(Vec3::new(1.2, 1.0, 1.0)).abs() < 1e-3);
        assert!((angle(Vec3::new(1.0, 1.2, 1.0)) - 120.0).abs() < 1e-3);
        assert!((angle(Vec3::new(1.0, 1.0, 1.2)) - 240.0).abs() < 1e-3);
        // The disc paints the same hues at those angles.
        let red = puck_color(GVec2::new(1.0, 0.0));
        assert!(red.r() > 200 && red.g() < 40 && red.b() < 40, "{red:?}");
        let green = puck_color(GVec2::from_angle(120f32.to_radians()));
        assert!(green.g() > 200 && green.r() < 40, "{green:?}");
        // A grey master change keeps the puck centred.
        let (p, m) = wheel_of(Vec3::splat(1.5), &GAIN);
        assert!(p.length() < 1e-6 && (m - 0.5).abs() < 1e-6);
    }

    #[test]
    fn dragging_moves_with_the_pointer_and_stays_in_the_disc() {
        // Right on screen is red; up on screen (negative y) is +y on the disc.
        let p = drag_puck(GVec2::ZERO, Vec2::new(10.0, 0.0), 50.0, false);
        assert!((p - GVec2::new(0.2, 0.0)).length() < 1e-6);
        let p = drag_puck(GVec2::ZERO, Vec2::new(0.0, -10.0), 50.0, false);
        assert!((p - GVec2::new(0.0, 0.2)).length() < 1e-6);
        let fine = drag_puck(GVec2::ZERO, Vec2::new(10.0, 0.0), 50.0, true);
        assert!((fine.x - 0.04).abs() < 1e-6, "Shift drags finely");
        let p = drag_puck(GVec2::new(0.9, 0.0), Vec2::new(500.0, 0.0), 50.0, false);
        assert!((p.length() - 1.0).abs() < 1e-6, "clamped to the rim");
    }

    #[test]
    fn channels_stay_in_range_and_bad_values_are_neutral() {
        // A full-strength blue gamma never makes a channel reach zero.
        let v = rgb_of(GVec2::from_angle(240f32.to_radians()), -0.8, &GAMMA);
        assert!(v.min_element() >= GAMMA.channel_min, "{v}");
        let (p, m) = wheel_of(Vec3::new(f32::NAN, 1.0, 1.0), &GAIN);
        assert_eq!((p, m), (GVec2::ZERO, 0.0));
    }
}
