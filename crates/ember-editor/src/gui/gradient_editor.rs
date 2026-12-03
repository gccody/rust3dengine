//! The colour-over-lifetime gradient editor of particle emitters (and of particle trails).
//!
//! Artists shape a gradient by looking at it, so the bar is the editor: each key is a
//! marker under the bar that is dragged sideways to change its time, clicked to select it
//! (the selected key's time and colour are edited in the row below; ‹ › in the toolbar step
//! through the keys), double-clicked on empty space to add a key with the colour shown there, and
//! removed by double-clicking it, from its right-click menu or with Delete. Presets give
//! common looks in one click. Like the curve graph (see [`super::curve_graph`]) the bar is
//! inset and kept clear of the inspector's scroll bar so the end markers can be grabbed.
//! The geometry (marker positions, hit testing, moving and inserting keys while keeping
//! them sorted) and the presets are plain functions with unit tests; the widget only feeds
//! them pointer positions.

use egui::{Color32, Pos2, Rect, Sense, Ui};
use ember_runtime::core::ParticleGradient;
use ember_runtime::core::glam::Vec4;
use ember_runtime::core::particles::{GradientKey, MAX_CURVE_KEYS};

use super::curve_graph::KeyAxis;
use super::icons;
use super::theme::PALETTE;
use super::widgets;

/// Height of the colour bar in pixels.
const BAR_HEIGHT: f32 = 18.0;
/// Height of the marker strip under the bar in pixels.
const MARKER_HEIGHT: f32 = 14.0;
/// Horizontal pointer distance in pixels within which a marker is grabbed.
pub const MARKER_GRAB: f32 = 8.0;
/// Horizontal inset of the bar so the end markers are not clipped.
const INSET: f32 = super::curve_graph::PAD_X;

/// Gradient presets offered by the editor, in menu order.
pub const PRESETS: [GradientPreset; 7] = [
    GradientPreset::FadeInOut,
    GradientPreset::FadeOut,
    GradientPreset::Fire,
    GradientPreset::Smoke,
    GradientPreset::Sparks,
    GradientPreset::Magic,
    GradientPreset::Rainbow,
];

/// A ready-made colour-over-lifetime gradient.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum GradientPreset {
    /// White, fading in quickly and out slowly.
    FadeInOut,
    /// White, fading out over the whole life.
    FadeOut,
    /// Bright yellow-white to orange to dark red, then gone.
    Fire,
    /// Grey puffs fading in, darkening and fading out.
    Smoke,
    /// White-hot to yellow to orange, fading out.
    Sparks,
    /// Cyan to violet, fading in and out.
    Magic,
    /// Through the hues of the rainbow.
    Rainbow,
}

impl GradientPreset {
    /// Menu label.
    #[must_use]
    pub fn label(self) -> &'static str {
        match self {
            Self::FadeInOut => "Fade in and out",
            Self::FadeOut => "Fade out",
            Self::Fire => "Fire",
            Self::Smoke => "Smoke",
            Self::Sparks => "Sparks",
            Self::Magic => "Magic",
            Self::Rainbow => "Rainbow",
        }
    }

    /// The gradient (linear colours, alpha is coverage).
    #[must_use]
    pub fn gradient(self) -> ParticleGradient {
        let c = |r: f32, g: f32, b: f32, a: f32| Vec4::new(r, g, b, a);
        let keys = match self {
            Self::FadeInOut => vec![
                (0.0, Vec4::new(1.0, 1.0, 1.0, 0.0)),
                (0.15, Vec4::ONE),
                (1.0, Vec4::new(1.0, 1.0, 1.0, 0.0)),
            ],
            Self::FadeOut => vec![(0.0, Vec4::ONE), (1.0, Vec4::new(1.0, 1.0, 1.0, 0.0))],
            Self::Fire => vec![
                (0.0, c(1.0, 0.9, 0.55, 0.0)),
                (0.08, c(1.0, 0.8, 0.35, 1.0)),
                (0.4, c(1.0, 0.35, 0.05, 0.9)),
                (0.75, c(0.45, 0.06, 0.01, 0.5)),
                (1.0, c(0.1, 0.02, 0.01, 0.0)),
            ],
            Self::Smoke => vec![
                (0.0, c(0.6, 0.6, 0.6, 0.0)),
                (0.2, c(0.55, 0.55, 0.55, 0.6)),
                (0.7, c(0.35, 0.35, 0.35, 0.35)),
                (1.0, c(0.25, 0.25, 0.25, 0.0)),
            ],
            Self::Sparks => vec![
                (0.0, c(1.0, 1.0, 0.9, 1.0)),
                (0.3, c(1.0, 0.85, 0.3, 1.0)),
                (0.7, c(1.0, 0.4, 0.05, 0.8)),
                (1.0, c(0.8, 0.15, 0.02, 0.0)),
            ],
            Self::Magic => vec![
                (0.0, c(0.2, 0.9, 1.0, 0.0)),
                (0.2, c(0.3, 0.8, 1.0, 1.0)),
                (0.7, c(0.6, 0.25, 1.0, 0.8)),
                (1.0, c(0.4, 0.05, 0.6, 0.0)),
            ],
            Self::Rainbow => vec![
                (0.0, c(1.0, 0.0, 0.0, 1.0)),
                (0.17, c(1.0, 0.5, 0.0, 1.0)),
                (0.33, c(1.0, 1.0, 0.0, 1.0)),
                (0.5, c(0.0, 1.0, 0.0, 1.0)),
                (0.67, c(0.0, 0.4, 1.0, 1.0)),
                (0.83, c(0.3, 0.0, 1.0, 1.0)),
                (1.0, c(0.8, 0.0, 1.0, 1.0)),
            ],
        };
        ParticleGradient::from_keys(&keys)
    }
}

/// The colour bar inside the widget rect (inset so end markers stay visible).
pub fn bar_rect(widget: Rect) -> Rect {
    Rect::from_min_max(
        egui::pos2(widget.left() + INSET, widget.top()),
        egui::pos2(widget.right() - INSET, widget.top() + BAR_HEIGHT),
    )
}

/// Screen x of time `t` on `bar`.
pub fn time_to_x(bar: Rect, t: f32) -> f32 {
    let t = if t.is_finite() {
        t.clamp(0.0, 1.0)
    } else {
        0.0
    };
    bar.left() + t * bar.width()
}

/// The time under screen x (clamped to `0..=1`; non-finite gives 0).
pub fn x_to_time(bar: Rect, x: f32) -> f32 {
    let t = (x - bar.left()) / bar.width().max(1.0);
    if t.is_finite() {
        t.clamp(0.0, 1.0)
    } else {
        0.0
    }
}

/// The key whose marker is nearest to `pos` horizontally within `radius` pixels, if any
/// (keys with non-finite fields are skipped).
pub fn marker_at(bar: Rect, keys: &[GradientKey], pos: Pos2, radius: f32) -> Option<usize> {
    keys.iter()
        .enumerate()
        .filter(|(_, k)| k.t.is_finite() && k.color.is_finite())
        .map(|(i, k)| (i, (time_to_x(bar, k.t) - pos.x).abs()))
        .filter(|(_, d)| *d <= radius)
        .min_by(|a, b| a.1.total_cmp(&b.1))
        .map(|(i, _)| i)
}

/// Moves key `index` to time `t` (clamped, non-finite gives 0) and re-sorts the keys by
/// time, the moved key staying in front of keys with the same time. Returns its new index,
/// or `None` for an index out of range.
pub fn move_key(g: &mut ParticleGradient, index: usize, t: f32) -> Option<usize> {
    let key = g.keys.get_mut(index)?;
    key.t = if t.is_finite() {
        t.clamp(0.0, 1.0)
    } else {
        0.0
    };
    Some(super::curve_graph::settle(&mut g.keys, index, |k| k.t))
}

/// Removes key `index` unless it is the last one left. Returns whether it was removed.
pub fn remove_key(g: &mut ParticleGradient, index: usize) -> bool {
    if g.keys.len() <= 1 || index >= g.keys.len() {
        return false;
    }
    g.keys.remove(index);
    true
}

/// Inserts a key at time `t` with the colour the gradient shows there, in time order.
/// Returns its index, or `None` at [`MAX_CURVE_KEYS`] keys.
pub fn insert_key(g: &mut ParticleGradient, t: f32) -> Option<usize> {
    if g.keys.len() >= MAX_CURVE_KEYS {
        return None;
    }
    let t = if t.is_finite() {
        t.clamp(0.0, 1.0)
    } else {
        0.0
    };
    let color = g.evaluate(t);
    g.keys.push(GradientKey { t, color });
    let last = g.keys.len() - 1;
    move_key(g, last, t)
}

/// An sRGB swatch colour of a linear key colour (alpha kept).
pub fn swatch(c: Vec4) -> Color32 {
    let c = if c.is_finite() {
        c.clamp(Vec4::ZERO, Vec4::ONE)
    } else {
        Vec4::ONE
    };
    egui::Rgba::from_rgba_unmultiplied(c.x, c.y, c.z, c.w).into()
}

/// Paints a checkerboard (so alpha shows) and the gradient over it.
fn paint_bar(p: &egui::Painter, bar: Rect, g: &ParticleGradient) {
    let cells = 24;
    let cw = bar.width() / cells as f32;
    let ch = bar.height() / 2.0;
    for i in 0..cells {
        for j in 0..2 {
            let shade = if (i + j) % 2 == 0 { 90 } else { 140 };
            let r = Rect::from_min_size(
                egui::pos2(bar.left() + i as f32 * cw, bar.top() + j as f32 * ch),
                egui::vec2(cw, ch),
            );
            p.rect_filled(r, 0.0, Color32::from_gray(shade));
        }
    }
    let steps = 64;
    let sw = bar.width() / steps as f32;
    for i in 0..steps {
        let t = (i as f32 + 0.5) / steps as f32;
        let r = Rect::from_min_size(
            egui::pos2(bar.left() + i as f32 * sw, bar.top()),
            egui::vec2(sw + 0.5, bar.height()),
        );
        p.rect_filled(r, 0.0, swatch(g.evaluate(t)));
    }
}

/// Per-widget state kept between frames: the dragged and the selected key.
#[derive(Clone, Copy, Debug, Default)]
struct State {
    dragging: Option<usize>,
    selected: usize,
    /// Where the context menu was opened (the pointer is over the menu afterwards).
    menu_at: Option<Pos2>,
    /// The bar owns the keyboard (see [`super::curve_graph::track_active`]).
    active: bool,
}

/// The bar and its markers. Returns true when the gradient changed.
fn bar(u: &mut Ui, st: &mut State, g: &mut ParticleGradient) -> bool {
    let mut changed = false;
    let width = (u.available_width() - super::curve_graph::scroll_bar_gutter(u)).max(80.0);
    let (rect, resp) = u.allocate_exact_size(
        egui::vec2(width, BAR_HEIGHT + MARKER_HEIGHT),
        Sense::click_and_drag(),
    );
    let bar = bar_rect(rect);
    super::curve_graph::track_active(u, rect, &mut st.active);
    let under = |pos: Option<Pos2>, g: &ParticleGradient| {
        pos.and_then(|p| marker_at(bar, &g.keys, p, MARKER_GRAB))
    };
    if resp.drag_started() {
        st.dragging = under(u.input(|i| i.pointer.press_origin()), g);
        if let Some(i) = st.dragging {
            st.selected = i;
        }
    }
    if resp.dragged()
        && let (Some(i), Some(pos)) = (st.dragging, resp.interact_pointer_pos())
    {
        match move_key(g, i, x_to_time(bar, pos.x)) {
            Some(n) => {
                st.dragging = Some(n);
                st.selected = n;
                changed = true;
            }
            None => st.dragging = None,
        }
    }
    if resp.drag_stopped() {
        st.dragging = None;
    }
    if resp.clicked() || resp.secondary_clicked() {
        if let Some(i) = under(resp.interact_pointer_pos(), g) {
            st.selected = i;
        }
        if resp.secondary_clicked() {
            st.menu_at = resp.interact_pointer_pos();
        }
    }
    if resp.double_clicked()
        && let Some(pos) = resp.interact_pointer_pos()
    {
        match marker_at(bar, &g.keys, pos, MARKER_GRAB) {
            Some(i) => changed |= remove_key(g, i),
            None => {
                if let Some(i) = insert_key(g, x_to_time(bar, pos.x)) {
                    st.selected = i;
                    changed = true;
                }
            }
        }
    }
    let mut remove = None;
    let mut add_at = None;
    let menu_pos = st.menu_at;
    resp.context_menu(|m| {
        let over = under(menu_pos, g);
        if m.add_enabled(
            over.is_some() && g.keys.len() > 1,
            egui::Button::new(format!("{}  Delete key", icons::TRASH)),
        )
        .clicked()
        {
            remove = over;
            m.close();
        }
        if m.add_enabled(
            g.keys.len() < MAX_CURVE_KEYS,
            egui::Button::new(format!("{}  Add key here", icons::PLUS)),
        )
        .clicked()
        {
            add_at = menu_pos;
            m.close();
        }
    });
    if super::curve_graph::take_delete(u, st.active) {
        remove = Some(st.selected);
    }
    if let Some(i) = remove {
        changed |= remove_key(g, i);
    }
    if let Some(pos) = add_at
        && let Some(i) = insert_key(g, x_to_time(bar, pos.x))
    {
        st.selected = i;
        changed = true;
    }
    st.selected = st.selected.min(g.keys.len().saturating_sub(1));

    // Paint: bar, then markers (selected and hovered ones highlighted).
    let p = u.painter_at(rect.expand(1.0));
    paint_bar(&p, bar, g);
    let hovered = st.dragging.or_else(|| under(resp.hover_pos(), g));
    if st.dragging.is_some() {
        u.ctx().set_cursor_icon(egui::CursorIcon::Grabbing);
    } else if hovered.is_some() {
        u.ctx().set_cursor_icon(egui::CursorIcon::Grab);
    }
    if st.active {
        p.rect_stroke(
            bar,
            0.0,
            egui::Stroke::new(1.0, PALETTE.accent.gamma_multiply(0.5)),
            egui::StrokeKind::Outside,
        );
    }
    for (i, k) in g.keys.iter().enumerate() {
        if !(k.t.is_finite() && k.color.is_finite()) {
            continue;
        }
        let x = time_to_x(bar, k.t);
        let top = bar.bottom() + 1.0;
        let hot = st.selected == i || hovered == Some(i);
        let outline = if hot { PALETTE.accent } else { PALETTE.text };
        let tri = vec![
            egui::pos2(x, top),
            egui::pos2(x - 6.0, top + 7.0),
            egui::pos2(x + 6.0, top + 7.0),
        ];
        p.add(egui::Shape::convex_polygon(
            tri,
            outline,
            egui::Stroke::NONE,
        ));
        let swatch_rect = Rect::from_center_size(egui::pos2(x, top + 9.5), egui::vec2(9.0, 6.0));
        p.rect_filled(swatch_rect, 1.0, swatch(k.color.with_w(1.0)));
        p.rect_stroke(
            swatch_rect,
            1.0,
            egui::Stroke::new(if hot { 1.5 } else { 1.0 }, outline),
            egui::StrokeKind::Outside,
        );
        p.vline(
            x,
            bar.y_range(),
            egui::Stroke::new(1.0, outline.gamma_multiply(0.6)),
        );
    }
    if changed {
        u.ctx().request_repaint();
    }
    changed
}

/// The selected key's row: its time and colour.
fn key_row(u: &mut Ui, st: &mut State, g: &mut ParticleGradient, axis: KeyAxis) -> bool {
    let i = st.selected;
    let n = g.keys.len();
    let Some(mut key) = g.keys.get(i).copied() else {
        return false;
    };
    let mut changed = false;
    let mut commit = false;
    widgets::row(u, &format!("Key {}/{n}", i + 1), |u| {
        let r = widgets::drag_f32(u, &mut key.t, 0.01, 0.0..=1.0).on_hover_text(axis.time_tip());
        changed |= r.changed();
        commit = r.drag_stopped() || r.lost_focus();
        let mut rgba =
            egui::Rgba::from_rgba_unmultiplied(key.color.x, key.color.y, key.color.z, key.color.w);
        if egui::color_picker::color_edit_button_rgba(
            u,
            &mut rgba,
            egui::color_picker::Alpha::OnlyBlend,
        )
        .changed()
        {
            let [r, g, b, a] = rgba.to_rgba_unmultiplied();
            let next = Vec4::new(r, g, b, a);
            if next.is_finite() {
                key.color = next;
                changed = true;
            }
        }
    });
    if changed && let Some(k) = g.keys.get_mut(i) {
        k.t = if key.t.is_finite() {
            key.t.clamp(0.0, 1.0)
        } else {
            0.0
        };
        k.color = key.color;
    }
    if commit && let Some(n) = move_key(g, i, key.t) {
        // Keep the time order once a typed time is committed.
        st.selected = n;
        changed = true;
    }
    changed
}

/// The gradient bar of a gradient over particle age with draggable key markers, the
/// toolbar (presets, add key) and the selected key's row. Returns true when the gradient
/// changed.
pub fn gradient_editor(u: &mut Ui, salt: (&str, u64), g: &mut ParticleGradient) -> bool {
    gradient_editor_along(u, salt, g, KeyAxis::Age)
}

/// [`gradient_editor`] for a gradient whose times mean `axis`.
pub fn gradient_editor_along(
    u: &mut Ui,
    salt: (&str, u64),
    g: &mut ParticleGradient,
    axis: KeyAxis,
) -> bool {
    let id = u.make_persistent_id(("gradient_editor", salt));
    let mut st: State = u.data(|d| d.get_temp(id)).unwrap_or_default();
    let mut changed = false;
    u.push_id(id, |u| {
        changed |= bar(u, &mut st, g);
        u.horizontal_wrapped(|u| {
            u.menu_button(format!("{}  Presets", icons::SPARKLE), |m| {
                for preset in PRESETS {
                    if m.button(preset.label()).clicked() {
                        *g = preset.gradient();
                        st.selected = 0;
                        changed = true;
                        m.close();
                    }
                }
            });
            let full = g.keys.len() >= MAX_CURVE_KEYS;
            if u.add_enabled(
                !full,
                egui::Button::new(format!("{}  Key", icons::PLUS)).small(),
            )
            .on_hover_text("Add a key in the widest gap")
            .clicked()
            {
                let times: Vec<f32> = g.keys.iter().map(|k| k.t).collect();
                if let Some(i) = insert_key(g, super::inspector_vfx::new_key_time(&times)) {
                    st.selected = i;
                    changed = true;
                }
            }
            if !g.keys.is_empty() && super::curve_graph::key_nav(u, &mut st.selected, g.keys.len())
            {
                changed |= remove_key(g, st.selected);
                st.selected = st.selected.min(g.keys.len().saturating_sub(1));
            }
            if g.keys.is_empty() {
                u.label(
                    egui::RichText::new("No keys: white, fully opaque")
                        .small()
                        .color(PALETTE.text_dim),
                );
            }
        });
        changed |= key_row(u, &mut st, g, axis);
        widgets::hint(
            u,
            "Drag markers · click to edit · double-click adds or removes · right-click for more",
        );
    });
    u.data_mut(|d| d.insert_temp(id, st));
    changed
}

#[cfg(test)]
mod tests {
    use super::*;

    fn bar() -> Rect {
        Rect::from_min_size(egui::pos2(10.0, 20.0), egui::vec2(200.0, 18.0))
    }

    #[test]
    fn time_mapping_round_trips_and_clamps() {
        let b = bar();
        for t in [0.0, 0.25, 0.5, 1.0] {
            assert!((x_to_time(b, time_to_x(b, t)) - t).abs() < 1e-6);
        }
        assert_eq!(x_to_time(b, -50.0), 0.0);
        assert_eq!(x_to_time(b, 5000.0), 1.0);
        assert_eq!(x_to_time(b, f32::NAN), 0.0);
        assert_eq!(time_to_x(b, f32::INFINITY), b.left());
    }

    #[test]
    fn markers_are_hit_horizontally() {
        let b = bar();
        let g = ParticleGradient::from_keys(&[
            (0.0, Vec4::ONE),
            (0.5, Vec4::ZERO),
            (1.0, Vec4::splat(f32::NAN)),
        ]);
        let x = time_to_x(b, 0.5);
        assert_eq!(
            marker_at(b, &g.keys, egui::pos2(x + 4.0, 0.0), MARKER_GRAB),
            Some(1)
        );
        assert_eq!(
            marker_at(b, &g.keys, egui::pos2(x + 30.0, 0.0), MARKER_GRAB),
            None
        );
        // The non-finite key is never grabbed.
        assert_eq!(
            marker_at(b, &g.keys, egui::pos2(b.right(), 0.0), MARKER_GRAB),
            None
        );
    }

    #[test]
    fn moving_and_inserting_keep_time_order() {
        let mut g = ParticleGradient::from_keys(&[
            (0.0, Vec4::ZERO),
            (0.5, Vec4::splat(0.5)),
            (1.0, Vec4::ONE),
        ]);
        assert_eq!(move_key(&mut g, 0, 0.75), Some(1));
        assert_eq!(
            g.keys[1].color,
            Vec4::ZERO,
            "the moved key travels with its colour"
        );
        assert!(g.keys.is_sorted_by(|a, b| a.t <= b.t));
        // Onto a neighbour's time: the moved key stays in front.
        assert_eq!(move_key(&mut g, 2, 0.75), Some(1));
        assert_eq!(g.keys[1].color, Vec4::ONE);
        assert_eq!(move_key(&mut g, 7, 0.1), None);
        assert_eq!(move_key(&mut g, 0, f32::NAN), Some(0));
        let before = g.evaluate(0.3);
        let i = insert_key(&mut g, 0.3).unwrap();
        assert_eq!(g.keys[i].color, before, "a new key keeps the look");
        while g.keys.len() < MAX_CURVE_KEYS {
            assert!(insert_key(&mut g, 0.9).is_some());
        }
        assert_eq!(insert_key(&mut g, 0.2), None);
        assert!(g.keys.is_sorted_by(|a, b| a.t <= b.t));
        assert!(!remove_key(&mut g, 99));
        while g.keys.len() > 1 {
            assert!(remove_key(&mut g, 0));
        }
        assert!(!remove_key(&mut g, 0), "the last key stays");
    }

    #[test]
    fn presets_are_sorted_and_valid() {
        for p in PRESETS {
            let g = p.gradient();
            assert!(g.keys.len() >= 2 && g.keys.len() <= MAX_CURVE_KEYS, "{p:?}");
            assert!(g.keys.is_sorted_by(|a, b| a.t <= b.t), "{p:?}");
            assert!(
                g.keys
                    .iter()
                    .all(|k| k.color.is_finite() && k.color.min_element() >= 0.0),
                "{p:?}"
            );
            assert!(!p.label().is_empty());
        }
    }
}
