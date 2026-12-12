//! Designed property rows for the look-development panels (Scene Settings,
//! light inspectors): every row has a human label, a tooltip with units, a
//! widget that fits the value (slider with a sensible range, dropdown for
//! enumerations, swatch for colours) and a reset-to-default arrow.
//!
//! The reset arrow follows Unreal's details panel: it appears only when the
//! value differs from the default, but its space is always reserved, so a
//! row never changes width (or moves the widgets after it) when a value is
//! edited. Rows that do not apply in the current configuration are shown
//! disabled rather than hidden for the same reason: a panel that reflows
//! under the cursor sends the next click to the wrong field.

use std::ops::RangeInclusive;

use egui::{Align, Layout, RichText, Ui};
use ember_runtime::core::glam::Vec3;

use super::color_field;
use super::icons;
use super::theme::PALETTE;
use super::widgets::{self, row_with_tip};

/// Width reserved at the right of every row for the reset arrow.
pub const RESET_WIDTH: f32 = 18.0;

/// The reset arrow (only drawn when `differs`; its space is always taken).
/// Returns true when clicked.
pub fn reset_button(u: &mut Ui, differs: bool) -> bool {
    let size = egui::vec2(RESET_WIDTH, super::theme::ROW_HEIGHT);
    if !differs {
        u.allocate_exact_size(size, egui::Sense::hover());
        return false;
    }
    u.add_sized(
        size,
        egui::Button::new(
            RichText::new(icons::ARROW_COUNTER_CLOCKWISE)
                .size(12.0)
                .color(PALETTE.accent),
        )
        .frame(false),
    )
    .on_hover_text("Reset to default")
    .clicked()
}

/// Where the label of the last row that changed is kept (see
/// [`take_changed_row`]).
fn changed_row_id() -> egui::Id {
    egui::Id::unique("prop_rows_changed_row")
}

/// The label of the last row that changed (or was reset) since the last
/// call, taken: the Scene Settings panel names its undo step after it
/// ("Set Fog › Density" rather than "Scene settings").
pub fn take_changed_row(ctx: &egui::Context) -> Option<String> {
    ctx.data_mut(|d| d.remove_temp::<String>(changed_row_id()))
}

/// Records `label` as the row that changed, for a row drawn without
/// [`prop`] (a custom slider): the undo step is then named after it.
pub fn note_changed_row(ctx: &egui::Context, label: &str) {
    ctx.data_mut(|d| d.insert_temp(changed_row_id(), label.to_string()));
}

/// A note that keeps its place: the space of the tallest of `all` (laid
/// out at the available width in `style`) is always taken, and `note`
/// (text and colour, `None`: nothing) is drawn in it. A note that appears
/// or changes with another setting then never moves the rows and cards
/// below it under the cursor.
pub fn reserved_note(
    u: &mut Ui,
    note: Option<(&str, egui::Color32)>,
    all: &[&str],
    style: egui::TextStyle,
) {
    let width = u.available_width();
    let font = style.resolve(u.style());
    let painter = u.painter().clone();
    let layout = |t: &str, color| painter.layout(t.to_string(), font.clone(), color, width);
    let height = all
        .iter()
        .chain(note.as_ref().map(|(t, _)| t))
        .map(|t| layout(t, egui::Color32::WHITE).size().y)
        .fold(0.0, f32::max)
        .ceil();
    // An exact rect with the text painted in it: a label's own rounding
    // would still let the height differ by a pixel between texts.
    let (rect, _) = u.allocate_exact_size(egui::vec2(width, height), egui::Sense::hover());
    if let Some((text, color)) = note
        && u.is_rect_visible(rect)
    {
        let color = if u.is_enabled() {
            color
        } else {
            color.gamma_multiply(0.5)
        };
        painter.galley(rect.min, layout(text, color), color);
    }
}

/// A labelled row with the reset arrow at its right end. `add` draws the
/// value widget in the remaining width and returns whether it changed;
/// `differs` says whether the arrow shows. Returns `(changed, reset)`:
/// the caller restores the default when `reset` is true.
pub fn prop(
    u: &mut Ui,
    label: &str,
    tip: &str,
    differs: bool,
    add: impl FnOnce(&mut Ui) -> bool,
) -> (bool, bool) {
    let tip = (!tip.is_empty()).then_some(tip);
    let (changed, reset) = row_with_tip(u, label, tip, |u| {
        u.with_layout(Layout::right_to_left(Align::Center), |u| {
            let reset = reset_button(u, differs);
            let changed = u
                .with_layout(Layout::left_to_right(Align::Center), add)
                .inner;
            (changed, reset)
        })
        .inner
    });
    if changed || reset {
        u.ctx()
            .data_mut(|d| d.insert_temp(changed_row_id(), label.to_string()));
    }
    (changed, reset)
}

/// [`prop`] for a value with a default: applies the reset and returns
/// whether anything changed.
fn prop_value<T: Copy>(
    u: &mut Ui,
    label: &str,
    tip: &str,
    differs: bool,
    v: &mut T,
    default: T,
    add: impl FnOnce(&mut Ui, &mut T) -> bool,
) -> bool {
    let (changed, reset) = prop(u, label, tip, differs, |u| add(u, v));
    if reset {
        *v = default;
    }
    changed || reset
}

/// Whether two floats differ by more than rounding noise.
pub fn differs(a: f32, b: f32) -> bool {
    !(a - b).abs().le(&(1e-6 * b.abs().max(1.0)))
}

/// A slider row. `unit` is appended to the value ("EV", "°", " m"), and
/// values typed outside the slider range are clamped to `range`. A stored
/// value outside the range is shown as it is (never rewritten by display).
pub fn slider(
    u: &mut Ui,
    label: &str,
    tip: &str,
    v: &mut f32,
    default: f32,
    range: RangeInclusive<f32>,
    unit: &str,
) -> bool {
    let limits = range.clone();
    slider_impl(
        u,
        label,
        tip,
        v,
        default,
        (range, limits),
        false,
        unit,
        decimals_for(unit),
    )
}

/// A slider row over the common `range` that accepts typed values up to
/// `limits` (Unreal's "slider range" and "clamp range"): the slider covers
/// what artists usually want, typing reaches the rest. Values are only
/// clamped when the user edits them.
#[allow(clippy::too_many_arguments)]
pub fn slider_typed(
    u: &mut Ui,
    label: &str,
    tip: &str,
    v: &mut f32,
    default: f32,
    range: RangeInclusive<f32>,
    limits: RangeInclusive<f32>,
    unit: &str,
) -> bool {
    slider_impl(
        u,
        label,
        tip,
        v,
        default,
        (range, limits),
        false,
        unit,
        decimals_for(unit),
    )
}

/// A logarithmic slider row (for values spanning decades: densities,
/// distances).
#[allow(clippy::too_many_arguments)]
pub fn log_slider(
    u: &mut Ui,
    label: &str,
    tip: &str,
    v: &mut f32,
    default: f32,
    range: RangeInclusive<f32>,
    unit: &str,
    decimals: usize,
) -> bool {
    let limits = range.clone();
    slider_impl(
        u,
        label,
        tip,
        v,
        default,
        (range, limits),
        true,
        unit,
        decimals,
    )
}

/// [`log_slider`] over the common `range`, accepting typed values up to
/// `limits` (see [`slider_typed`]); a logarithmic slider cannot reach 0,
/// typing can.
#[allow(clippy::too_many_arguments)]
pub fn log_slider_typed(
    u: &mut Ui,
    label: &str,
    tip: &str,
    v: &mut f32,
    default: f32,
    range: RangeInclusive<f32>,
    limits: RangeInclusive<f32>,
    unit: &str,
    decimals: usize,
) -> bool {
    slider_impl(
        u,
        label,
        tip,
        v,
        default,
        (range, limits),
        true,
        unit,
        decimals,
    )
}

#[allow(clippy::too_many_arguments)]
fn slider_impl(
    u: &mut Ui,
    label: &str,
    tip: &str,
    v: &mut f32,
    default: f32,
    (range, limits): (RangeInclusive<f32>, RangeInclusive<f32>),
    logarithmic: bool,
    unit: &str,
    decimals: usize,
) -> bool {
    let before = *v;
    let d = differs(*v, default);
    let (mut typing, mut committed) = (false, false);
    let mut changed = prop_value(u, label, tip, d, v, default, |u, v| {
        u.spacing_mut().slider_width = (u.available_width() - 70.0).max(40.0);
        // egui never clamps here; edits are clamped to `limits` below, so
        // a stored value outside them survives being displayed.
        let r = widgets::add_slider(
            u,
            egui::Slider::new(v, range)
                .clamping(egui::SliderClamping::Never)
                .logarithmic(logarithmic)
                .suffix(unit)
                .max_decimals(decimals),
        );
        typing = r.has_focus();
        committed = r.lost_focus();
        r.changed()
    });
    // A typed value passes through partial numbers ("3" on the way to "3800"): clamping
    // those would rewrite the text being typed, so typed values are clamped when the
    // field is left.
    if ((changed && !typing) || committed) && v.is_finite() {
        let clamped = v.clamp(*limits.start(), *limits.end());
        changed |= clamped != *v;
        *v = clamped;
    }
    keep_finite(v, before, changed)
}

/// A number row edited by dragging or typing (unbounded-ish values).
#[allow(clippy::too_many_arguments)]
pub fn drag(
    u: &mut Ui,
    label: &str,
    tip: &str,
    v: &mut f32,
    default: f32,
    speed: f64,
    range: RangeInclusive<f32>,
    unit: &str,
) -> bool {
    let before = *v;
    let d = differs(*v, default);
    let changed = prop_value(u, label, tip, d, v, default, |u, v| {
        let m = super::mixed::next_field(u);
        widgets::add_number(
            u,
            egui::DragValue::new(v)
                .speed(speed)
                .range(range)
                .clamp_existing_to_range(false)
                .max_decimals(widgets::decimals(speed))
                .suffix(unit)
                .update_while_editing(false),
            (m != 0).then_some(m),
        )
        .changed()
    });
    keep_finite(v, before, changed)
}

/// An integer drag row.
pub fn drag_u32(
    u: &mut Ui,
    label: &str,
    tip: &str,
    v: &mut u32,
    default: u32,
    range: RangeInclusive<u32>,
) -> bool {
    let d = *v != default;
    prop_value(u, label, tip, d, v, default, |u, v| {
        widgets::number(
            u,
            egui::DragValue::new(v)
                .range(range)
                .clamp_existing_to_range(false),
        )
        .changed()
    })
}

/// A checkbox row.
pub fn toggle(u: &mut Ui, label: &str, tip: &str, v: &mut bool, default: bool) -> bool {
    let d = *v != default;
    prop_value(u, label, tip, d, v, default, |u, v| {
        widgets::checkbox(u, v).changed()
    })
}

/// A linear-RGB colour row (swatch with picker and hex field).
pub fn color(u: &mut Ui, label: &str, tip: &str, c: &mut Vec3, default: Vec3) -> bool {
    let d = !c.abs_diff_eq(default, 1e-6);
    prop_value(u, label, tip, d, c, default, |u, c| {
        color_field::color3(u, label, c, widgets::ColorSpace::Linear)
    })
}

/// A dropdown row choosing one of `options` (value, label, explanation).
/// A stored value that is not among the options shows as "Custom (…)" and
/// is kept until the user picks one.
pub fn choice<T: Copy + PartialEq + std::fmt::Debug>(
    u: &mut Ui,
    label: &str,
    tip: &str,
    id: impl std::hash::Hash + std::fmt::Debug,
    v: &mut T,
    default: T,
    options: &[(T, &str, &str)],
) -> bool {
    let d = *v != default;
    let current = options.iter().find(|(o, _, _)| o == v);
    let text = match current {
        Some((_, name, _)) => (*name).to_string(),
        None => format!("Unsupported ({v:?})"),
    };
    let mut picked: Option<T> = None;
    let (changed, reset) = prop(u, label, tip, d, |u| {
        let mut changed = false;
        egui::ComboBox::from_id_salt(id)
            .selected_text(text)
            .truncate()
            .width((u.available_width() - 4.0).clamp(60.0, 240.0))
            .show_ui(u, |u| {
                for (o, name, explain) in options {
                    let r = u.selectable_label(o == v, *name);
                    let r = if explain.is_empty() {
                        r
                    } else {
                        r.on_hover_text(*explain)
                    };
                    if r.clicked() && o != v {
                        picked = Some(*o);
                        changed = true;
                    }
                }
            });
        changed
    });
    if reset {
        picked = Some(default);
    }
    if let Some(p) = picked {
        *v = p;
    }
    changed || reset
}

/// A min/max pair edited with two drag values ("-5 EV .. 5 EV"); keeps
/// `min <= max`.
#[allow(clippy::too_many_arguments)]
pub fn min_max(
    u: &mut Ui,
    label: &str,
    tip: &str,
    min: &mut f32,
    max: &mut f32,
    defaults: (f32, f32),
    range: RangeInclusive<f32>,
    unit: &str,
) -> bool {
    let (bmin, bmax) = (*min, *max);
    let d = differs(*min, defaults.0) || differs(*max, defaults.1);
    let (changed, reset) = prop(u, label, tip, d, |u| {
        let mut c = false;
        c |= u
            .add(
                egui::DragValue::new(min)
                    .speed(0.05)
                    .range(range.clone())
                    .clamp_existing_to_range(false)
                    .max_decimals(2)
                    .suffix(unit),
            )
            .changed();
        u.label(RichText::new("to").color(PALETTE.text_faint));
        c |= u
            .add(
                egui::DragValue::new(max)
                    .speed(0.05)
                    .range(range)
                    .clamp_existing_to_range(false)
                    .max_decimals(2)
                    .suffix(unit),
            )
            .changed();
        c
    });
    if reset {
        (*min, *max) = defaults;
    }
    if !(min.is_finite() && max.is_finite()) {
        (*min, *max) = (bmin, bmax);
        return false;
    }
    let changed = changed || reset;
    // Only an edit is fixed up: a stored inverted pair is shown as it is
    // (displaying a row must never write the scene).
    if changed && *min > *max {
        // Keep the side the user moved.
        if *min != bmin {
            *max = *min;
        } else {
            *min = *max;
        }
    }
    changed
}

/// A small sub-heading inside a section ("White balance", "Height fog").
pub fn subheading(u: &mut Ui, text: &str) {
    u.add_space(4.0);
    u.label(RichText::new(text).small().strong().color(PALETTE.text_dim));
}

fn keep_finite(v: &mut f32, before: f32, changed: bool) -> bool {
    if !v.is_finite() {
        *v = before;
        return false;
    }
    changed
}

/// Decimals shown for a slider with this unit (angles and Kelvin need
/// none or one, factors two).
fn decimals_for(unit: &str) -> usize {
    match unit.trim() {
        "K" => 0,
        "°" => 1,
        _ => 2,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn differences_ignore_rounding_noise() {
        assert!(!differs(1.0, 1.0));
        assert!(!differs(1.0 + 1e-8, 1.0));
        assert!(differs(1.01, 1.0));
        assert!(!differs(6500.0001, 6500.0));
        assert!(differs(f32::NAN, 0.0));
    }

    #[test]
    fn units_choose_their_precision() {
        assert_eq!(decimals_for(" K"), 0);
        assert_eq!(decimals_for("°"), 1);
        assert_eq!(decimals_for(" EV"), 2);
    }

    /// Runs `f` inside a throwaway frame.
    fn frame(f: impl FnOnce(&mut Ui)) {
        let ctx = egui::Context::default();
        let mut f = Some(f);
        let mut out = ctx.run_ui(egui::RawInput::default(), |root| {
            egui::CentralPanel::default().show(root, |u| {
                if let Some(f) = f.take() {
                    f(u);
                }
            });
        });
        out.textures_delta.clear();
    }

    #[test]
    fn displaying_rows_never_changes_values() {
        frame(|u| {
            // Out-of-range stored values are shown, not rewritten.
            let mut v = 50.0;
            assert!(!slider(u, "S", "", &mut v, 1.0, 0.0..=10.0, ""));
            assert_eq!(v, 50.0);
            let mut b = true;
            assert!(!toggle(u, "T", "", &mut b, false));
            let mut c = Vec3::new(0.2, 0.3, 0.4);
            assert!(!color(u, "C", "", &mut c, Vec3::ONE));
            assert_eq!(c, Vec3::new(0.2, 0.3, 0.4));
            let mut msaa = 3u32;
            let opts = [(1u32, "Off", ""), (4, "4×", "")];
            assert!(!choice(u, "M", "", "m", &mut msaa, 1, &opts));
            assert_eq!(msaa, 3, "an unsupported value is kept until picked");
            // Out of range and inverted pairs stay as stored.
            for (a, b) in [(-5.0, 5.0), (-20.0, 18.0), (8.0, -8.0)] {
                let (mut lo, mut hi) = (a, b);
                assert!(!min_max(
                    u,
                    "R",
                    "",
                    &mut lo,
                    &mut hi,
                    (-5.0, 5.0),
                    -16.0..=16.0,
                    ""
                ));
                assert_eq!((lo, hi), (a, b));
            }
            let mut n = 40u32;
            assert!(!drag_u32(u, "N", "", &mut n, 8, 0..=32));
            assert_eq!(n, 40);
            let mut d = -3.0;
            assert!(!drag(u, "D", "", &mut d, 1.0, 0.1, 0.0..=10.0, " m"));
            assert_eq!(d, -3.0);
            let mut t = 12.0;
            assert!(!slider_typed(
                u,
                "T",
                "",
                &mut t,
                0.0,
                -5.0..=5.0,
                -10.0..=10.0,
                ""
            ));
            assert_eq!(t, 12.0, "beyond even the typed limits");
            let mut zero = 0.0;
            assert!(!log_slider_typed(
                u,
                "L",
                "",
                &mut zero,
                1.0,
                0.05..=50.0,
                0.0..=100.0,
                "",
                2
            ));
            assert_eq!(zero, 0.0, "a log slider shows 0 without moving it");
            let mut big = 1e6;
            assert!(!log_slider(u, "B", "", &mut big, 1.0, 0.01..=10.0, "", 2));
            assert_eq!(big, 1e6);
            // The light temperature row, in a panel too narrow for its
            // slider (a drag value then) and in a wide one.
            for width in [90.0, 400.0] {
                u.allocate_ui(egui::vec2(width, 20.0), |u| {
                    for k in [90_000.0, 100.0] {
                        let (mut on, mut kelvin) = (true, k);
                        assert!(!super::super::inspector_lights::temperature_row(
                            u,
                            &mut on,
                            &mut kelvin
                        ));
                        assert_eq!(kelvin, k, "{width}");
                    }
                });
            }
        });
    }
}
