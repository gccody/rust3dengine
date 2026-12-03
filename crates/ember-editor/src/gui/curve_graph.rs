//! The interactive graph of a particle curve (size over lifetime and similar multipliers).
//!
//! Users shape a curve by its look, so the graph is the main editor: keys are dragged with
//! the mouse (time horizontally, value vertically), a double click on empty space adds a key
//! there and a double click on a key removes it. The numeric key rows below the graph stay
//! for exact values. The vertical scale is frozen while a key is dragged (otherwise the
//! axis would rescale under the pointer as the largest key moves) and grows with headroom
//! afterwards, so a key can be pulled higher with each drag. The geometry (scale, screen
//! mapping, hit testing, moving and inserting keys while keeping them sorted) is plain
//! functions with unit tests; the widget only feeds them pointer positions.

use egui::{Pos2, Rect, Sense, Ui};
use ember_runtime::core::ParticleCurve;
use ember_runtime::core::particles::{CurveKey, MAX_CURVE_KEYS};

use super::theme::PALETTE;

/// Largest value a curve key can be given in the editor.
pub const MAX_KEY_VALUE: f32 = 100.0;
/// Inner vertical padding of the plot in pixels.
const PAD: f32 = 4.0;
/// Pointer distance in pixels within which a key is grabbed.
pub const GRAB_RADIUS: f32 = 7.0;
/// Height of the graph in pixels.
const HEIGHT: f32 = 64.0;

/// The vertical scale of a curve's graph: the largest finite key value with 25 % headroom,
/// rounded up to a multiple of 0.5, never below 1 or above [`MAX_KEY_VALUE`].
pub fn plot_top(curve: &ParticleCurve) -> f32 {
    let max = curve
        .keys
        .iter()
        .map(|k| k.value)
        .filter(|v| v.is_finite())
        .fold(0.0f32, f32::max);
    ((max * 1.25 * 2.0).ceil() / 2.0).clamp(1.0, MAX_KEY_VALUE)
}

/// Screen position of `(t, value)` in a graph occupying `rect` with scale `top`.
pub fn to_screen(rect: Rect, top: f32, t: f32, value: f32) -> Pos2 {
    let top = top.max(f32::EPSILON);
    egui::pos2(
        rect.left() + t.clamp(0.0, 1.0) * rect.width(),
        rect.bottom() - PAD - (value / top).clamp(0.0, 1.0) * (rect.height() - 2.0 * PAD),
    )
}

/// The `(t, value)` under screen position `pos`: `t` clamped to `0..=1`, the value to
/// `0..=top`. Non-finite input gives `(0, 0)`.
pub fn from_screen(rect: Rect, top: f32, pos: Pos2) -> (f32, f32) {
    let w = rect.width().max(1.0);
    let h = (rect.height() - 2.0 * PAD).max(1.0);
    let t = (pos.x - rect.left()) / w;
    let v = (rect.bottom() - PAD - pos.y) / h * top;
    let t = if t.is_finite() {
        t.clamp(0.0, 1.0)
    } else {
        0.0
    };
    let v = if v.is_finite() {
        v.clamp(0.0, top.clamp(0.0, MAX_KEY_VALUE))
    } else {
        0.0
    };
    (t, v)
}

/// The key nearest to `pos` within `radius` pixels, if any (keys with non-finite fields are
/// skipped).
pub fn key_at(rect: Rect, top: f32, keys: &[CurveKey], pos: Pos2, radius: f32) -> Option<usize> {
    keys.iter()
        .enumerate()
        .filter(|(_, k)| k.t.is_finite() && k.value.is_finite())
        .map(|(i, k)| (i, to_screen(rect, top, k.t, k.value).distance(pos)))
        .filter(|(_, d)| *d <= radius)
        .min_by(|a, b| a.1.total_cmp(&b.1))
        .map(|(i, _)| i)
}

/// Moves key `index` to `(t, value)` (clamped like [`from_screen`]) and re-sorts the keys
/// by time. Returns the key's new index (it changes when the key passes a neighbour), or
/// `None` for an index out of range.
pub fn move_key(curve: &mut ParticleCurve, index: usize, t: f32, value: f32) -> Option<usize> {
    let key = curve.keys.get_mut(index)?;
    key.t = if t.is_finite() {
        t.clamp(0.0, 1.0)
    } else {
        0.0
    };
    key.value = if value.is_finite() {
        value.clamp(0.0, MAX_KEY_VALUE)
    } else {
        0.0
    };
    let moved = *key;
    // Stable sort, then find the moved key: among equal times it keeps its place relative
    // to the others, so dragging onto a neighbour's time does not make the keys flicker.
    let mut order: Vec<usize> = (0..curve.keys.len()).collect();
    order.sort_by(|a, b| curve.keys[*a].t.total_cmp(&curve.keys[*b].t));
    let new_index = order.iter().position(|i| *i == index)?;
    curve.keys = order.iter().map(|i| curve.keys[*i]).collect();
    debug_assert_eq!(curve.keys[new_index], moved);
    Some(new_index)
}

/// Inserts a key at `(t, value)` in time order. Returns its index, or `None` when the curve
/// already has [`MAX_CURVE_KEYS`] keys.
pub fn insert_key(curve: &mut ParticleCurve, t: f32, value: f32) -> Option<usize> {
    if curve.keys.len() >= MAX_CURVE_KEYS {
        return None;
    }
    curve.keys.push(CurveKey { t: 0.0, value: 0.0 });
    let last = curve.keys.len() - 1;
    move_key(curve, last, t, value)
}

/// What a drag in progress holds on to: the key's index and the frozen scale.
#[derive(Clone, Copy, Debug)]
struct Drag {
    index: usize,
    top: f32,
}

/// The curve graph with draggable keys. Returns true when the curve changed.
pub fn curve_graph(u: &mut Ui, salt: (&str, u64), curve: &mut ParticleCurve) -> bool {
    let width = u.available_width().max(60.0);
    let (rect, resp) = u.allocate_exact_size(egui::vec2(width, HEIGHT), Sense::click_and_drag());
    let drag_id = u.make_persistent_id(("curve_drag", salt));
    let mut drag: Option<Drag> = u.data(|d| d.get_temp(drag_id));
    let top = drag.map_or_else(|| plot_top(curve), |d| d.top);
    let mut changed = false;

    if resp.drag_started() {
        let origin = u.input(|i| i.pointer.press_origin());
        drag = origin
            .and_then(|p| key_at(rect, top, &curve.keys, p, GRAB_RADIUS))
            .map(|index| Drag { index, top });
    }
    if resp.dragged()
        && let (Some(d), Some(pos)) = (drag.as_mut(), resp.interact_pointer_pos())
    {
        let (t, v) = from_screen(rect, d.top, pos);
        if let Some(i) = move_key(curve, d.index, t, v) {
            d.index = i;
            changed = true;
        } else {
            drag = None;
        }
    }
    if resp.drag_stopped() {
        drag = None;
    }
    if resp.double_clicked()
        && let Some(pos) = resp.interact_pointer_pos()
    {
        if let Some(i) = key_at(rect, top, &curve.keys, pos, GRAB_RADIUS) {
            curve.keys.remove(i);
            changed = true;
        } else {
            let (t, v) = from_screen(rect, top, pos);
            changed |= insert_key(curve, t, v).is_some();
        }
    }
    u.data_mut(|d| match drag {
        Some(v) => {
            d.insert_temp(drag_id, v);
        }
        None => d.remove::<Drag>(drag_id),
    });

    let hovered_key = resp
        .hover_pos()
        .and_then(|p| key_at(rect, top, &curve.keys, p, GRAB_RADIUS))
        .or(drag.map(|d| d.index));
    let p = u.painter_at(rect);
    p.rect_filled(rect, 3.0, PALETTE.bg_deep);
    // Guide line at value 1 (no change) when it is inside the scale.
    if top > 1.0 {
        let y = to_screen(rect, top, 0.0, 1.0).y;
        p.hline(
            rect.x_range(),
            y,
            egui::Stroke::new(1.0, PALETTE.text_dim.gamma_multiply(0.35)),
        );
    }
    let points: Vec<Pos2> = (0..=48)
        .map(|i| {
            let t = i as f32 / 48.0;
            to_screen(rect, top, t, curve.evaluate(t))
        })
        .collect();
    p.add(egui::Shape::line(
        points,
        egui::Stroke::new(1.5, PALETTE.accent),
    ));
    for (i, k) in curve.keys.iter().enumerate() {
        if k.t.is_finite() && k.value.is_finite() {
            let hot = hovered_key == Some(i);
            p.circle_filled(
                to_screen(rect, top, k.t, k.value),
                if hot { 4.5 } else { 3.5 },
                if hot { PALETTE.accent } else { PALETTE.text },
            );
        }
    }
    if let Some(k) = hovered_key.and_then(|i| curve.keys.get(i)) {
        resp.clone().on_hover_text_at_pointer(format!(
            "age {:.2}  ×{:.2}\nDrag to move, double-click to remove",
            k.t, k.value
        ));
    } else if drag.is_none() {
        // Below the graph, not at the pointer, so it never covers the curve.
        resp.clone().on_hover_text(format!(
            "Scale 0 … {top}\nDrag a key to move it, double-click to add one"
        ));
    }
    if changed {
        u.ctx().request_repaint();
    }
    changed
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rect() -> Rect {
        Rect::from_min_size(egui::pos2(10.0, 20.0), egui::vec2(200.0, 64.0))
    }

    #[test]
    fn plot_scale_has_headroom_and_bounds() {
        assert_eq!(plot_top(&ParticleCurve::default()), 1.0);
        assert_eq!(plot_top(&ParticleCurve::from_keys(&[(0.0, 0.2)])), 1.0);
        assert_eq!(plot_top(&ParticleCurve::from_keys(&[(0.0, 2.0)])), 2.5);
        assert_eq!(
            plot_top(&ParticleCurve::from_keys(&[(0.0, f32::NAN), (1.0, 1e9)])),
            MAX_KEY_VALUE
        );
    }

    #[test]
    fn screen_mapping_round_trips() {
        let r = rect();
        for (t, v) in [(0.0, 0.0), (0.25, 0.5), (1.0, 2.0), (0.6, 1.3)] {
            let p = to_screen(r, 2.0, t, v);
            let (t2, v2) = from_screen(r, 2.0, p);
            assert!((t - t2).abs() < 1e-5 && (v - v2).abs() < 1e-5, "{t},{v}");
        }
        // Outside the graph clamps to its edges.
        assert_eq!(from_screen(r, 2.0, egui::pos2(-100.0, 1000.0)), (0.0, 0.0));
        assert_eq!(from_screen(r, 2.0, egui::pos2(1000.0, -1000.0)), (1.0, 2.0));
        assert_eq!(
            from_screen(r, 2.0, egui::pos2(f32::NAN, f32::INFINITY)),
            (0.0, 0.0)
        );
    }

    #[test]
    fn keys_are_hit_within_the_grab_radius() {
        let r = rect();
        let c = ParticleCurve::from_keys(&[(0.0, 1.0), (0.5, 0.5), (1.0, f32::NAN)]);
        let k1 = to_screen(r, 1.0, 0.5, 0.5);
        assert_eq!(key_at(r, 1.0, &c.keys, k1, GRAB_RADIUS), Some(1));
        assert_eq!(
            key_at(r, 1.0, &c.keys, k1 + egui::vec2(5.0, 0.0), GRAB_RADIUS),
            Some(1)
        );
        assert_eq!(
            key_at(r, 1.0, &c.keys, k1 + egui::vec2(20.0, 0.0), GRAB_RADIUS),
            None
        );
        // The non-finite key is never grabbed.
        let corner = egui::pos2(r.right(), r.top());
        assert_eq!(key_at(r, 1.0, &c.keys, corner, 50.0), None);
    }

    #[test]
    fn moving_a_key_past_a_neighbour_follows_it() {
        let mut c = ParticleCurve::from_keys(&[(0.0, 1.0), (0.5, 0.5), (1.0, 0.0)]);
        assert_eq!(move_key(&mut c, 0, 0.75, 2.0), Some(1));
        let times: Vec<f32> = c.keys.iter().map(|k| k.t).collect();
        assert_eq!(times, vec![0.5, 0.75, 1.0]);
        assert_eq!(c.keys[1].value, 2.0);
        // Values and times are clamped, bad input sanitised.
        // Onto a neighbour's time: the stable sort keeps the dragged key in front.
        assert_eq!(move_key(&mut c, 1, 7.0, 1e6), Some(1));
        assert_eq!(c.keys[1].t, 1.0);
        assert_eq!(c.keys[1].value, MAX_KEY_VALUE);
        assert_eq!(c.keys[2].value, 0.0);
        assert_eq!(move_key(&mut c, 1, f32::NAN, f32::NAN), Some(0));
        assert_eq!((c.keys[0].t, c.keys[0].value), (0.0, 0.0));
        assert_eq!(move_key(&mut c, 9, 0.0, 0.0), None);
    }

    #[test]
    fn inserting_keys_keeps_order_and_the_cap() {
        let mut c = ParticleCurve::from_keys(&[(0.0, 1.0), (1.0, 0.0)]);
        assert_eq!(insert_key(&mut c, 0.5, 3.0), Some(1));
        assert_eq!(c.keys[1], CurveKey { t: 0.5, value: 3.0 });
        while c.keys.len() < MAX_CURVE_KEYS {
            assert!(insert_key(&mut c, 0.25, 1.0).is_some());
        }
        assert_eq!(insert_key(&mut c, 0.1, 1.0), None);
        assert!(c.keys.is_sorted_by(|a, b| a.t <= b.t));
    }
}
