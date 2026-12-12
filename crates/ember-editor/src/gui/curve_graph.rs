//! The curve editor of particle emitters (size over lifetime, trail width and similar
//! multipliers).
//!
//! Users shape a curve by its look, so the graph is the editor:
//!
//! * dragging a key moves it (age horizontally, value vertically);
//! * dragging the curve line between keys adds a key there and moves it, so grabbing the
//!   curve where it should change does what it looks like it does;
//! * a click selects a key (its exact age and value are edited in the row below, and the
//!   ‹ › buttons step through the keys), a double click on empty space adds a key and a
//!   double click on a key removes it, as do its right-click menu and Delete;
//! * the toolbar picks the interpolation (straight segments or smooth, never overshooting)
//!   and offers presets.
//!
//! Round 4 and 5 testers reported that dragging did nothing. Two things combined: only the
//! small key dots reacted (the tester grabbed the middle of the line, where there was no
//! key), and the plot filled the whole inspector width, so the key at age 1 sat under the
//! inspector's floating scroll bar, which took the drag and scrolled the panel instead. The
//! plot is now inset from both edges and kept clear of the scroll bar, and the line itself
//! is draggable. The vertical scale is frozen while a key is dragged (otherwise the axis
//! would rescale under the pointer) and grows with headroom afterwards. The geometry is
//! plain functions with unit tests, and `particle_input_tests` drives the widget with real
//! pointer events.

use egui::{CursorIcon, Pos2, Rect, Sense, Ui};
use ember_runtime::core::ParticleCurve;
use ember_runtime::core::particles::{CurveInterpolation, CurveKey, MAX_CURVE_KEYS};

use super::icons;
use super::theme::PALETTE;
use super::widgets;

/// Largest value a curve key can be given in the editor.
pub const MAX_KEY_VALUE: f32 = 100.0;
/// Inner vertical padding of the plot in pixels.
const PAD_Y: f32 = 6.0;
/// Horizontal inset of the plot inside the widget, so the end keys are drawn and grabbed
/// whole.
pub const PAD_X: f32 = 9.0;
/// Pointer distance in pixels within which a key is grabbed.
pub const GRAB_RADIUS: f32 = 9.0;
/// Vertical pointer distance in pixels within which the curve line is grabbed.
pub const LINE_GRAB: f32 = 7.0;
/// Height of the graph in pixels.
const HEIGHT: f32 = 84.0;

/// Width kept free at the right of a widget that spans the inspector, so its right end is
/// not under the floating scroll bar (which takes the pointer there).
pub fn scroll_bar_gutter(u: &Ui) -> f32 {
    let s = &u.spacing().scroll;
    s.bar_width + s.bar_inner_margin + s.bar_outer_margin + 2.0
}

/// The plot area inside the widget rect.
pub fn plot_rect(widget: Rect) -> Rect {
    Rect::from_min_max(
        egui::pos2(widget.left() + PAD_X, widget.top() + PAD_Y),
        egui::pos2(widget.right() - PAD_X, widget.bottom() - PAD_Y),
    )
}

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

/// Screen position of `(t, value)` on `plot` with scale `top`.
pub fn to_screen(plot: Rect, top: f32, t: f32, value: f32) -> Pos2 {
    let top = top.max(f32::EPSILON);
    let t = if t.is_finite() {
        t.clamp(0.0, 1.0)
    } else {
        0.0
    };
    let v = if value.is_finite() {
        (value / top).clamp(0.0, 1.0)
    } else {
        0.0
    };
    egui::pos2(
        plot.left() + t * plot.width(),
        plot.bottom() - v * plot.height(),
    )
}

/// The `(t, value)` a key dragged to `pos` takes: like [`from_screen`] inside the plot,
/// but above it the value keeps growing, doubling with every plot height (up to
/// [`MAX_KEY_VALUE`]), so one drag upwards reaches any value; the graph's scale then grows
/// to show it.
pub fn drag_target(plot: Rect, top: f32, pos: Pos2) -> (f32, f32) {
    let (t, _) = from_screen(plot, top, pos);
    let height = plot.height().max(1.0);
    let v = if pos.y < plot.top() {
        top.max(f32::EPSILON) * ((plot.top() - pos.y) / height).min(16.0).exp2()
    } else {
        (plot.bottom() - pos.y) / height * top
    };
    let v = if v.is_finite() {
        v.clamp(0.0, MAX_KEY_VALUE)
    } else {
        0.0
    };
    (t, v)
}

/// What the times of a key editor mean, for its tooltips.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum KeyAxis {
    /// Particle age (size, speed and colour over lifetime).
    Age,
    /// Position along a trail (width and colour over the trail).
    Trail,
    /// Time in the emitter's cycle (emission rate over time).
    Cycle,
}

impl KeyAxis {
    /// Tooltip of the key time field.
    pub fn time_tip(self) -> &'static str {
        match self {
            Self::Age => "Particle age (0 = born, 1 = dies)",
            Self::Trail => "Position along the trail (0 = head, 1 = tail)",
            Self::Cycle => "Time in the emission cycle (0 = start, 1 = end of Duration)",
        }
    }

    /// Tooltip of a curve key's value field.
    pub fn value_tip(self) -> &'static str {
        match self {
            Self::Age => "Multiplier at that age",
            Self::Trail => "Multiplier at that point of the trail",
            Self::Cycle => "Rate multiplier at that time of the cycle",
        }
    }
}

/// Keeps track of whether a key editor owns the keyboard (Delete removes its selected
/// key) without taking egui focus: egui focus would block the editor's shortcuts (Ctrl+Z)
/// and keep the inspector's undo step open (see `inspector::end_if_idle`). A press on the
/// widget activates it, a press anywhere else deactivates it.
pub(super) fn track_active(u: &Ui, rect: Rect, active: &mut bool) {
    if let Some(origin) = u.input(|i| {
        i.pointer
            .any_pressed()
            .then(|| i.pointer.press_origin())
            .flatten()
    }) {
        *active = rect.contains(origin);
    }
}

/// Whether an active key editor takes Delete / Backspace this frame (consuming it): never
/// while a text field has the keyboard.
pub(super) fn take_delete(u: &Ui, active: bool) -> bool {
    active
        && u.memory(|m| m.focused().is_none())
        && u.input_mut(|i| {
            i.consume_key(egui::Modifiers::NONE, egui::Key::Delete)
                || i.consume_key(egui::Modifiers::NONE, egui::Key::Backspace)
        })
}

/// The `(t, value)` under screen position `pos`: `t` clamped to `0..=1`, the value to
/// `0..=top`. Non-finite input gives `(0, 0)`.
pub fn from_screen(plot: Rect, top: f32, pos: Pos2) -> (f32, f32) {
    let t = (pos.x - plot.left()) / plot.width().max(1.0);
    let v = (plot.bottom() - pos.y) / plot.height().max(1.0) * top;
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
pub fn key_at(plot: Rect, top: f32, keys: &[CurveKey], pos: Pos2, radius: f32) -> Option<usize> {
    keys.iter()
        .enumerate()
        .filter(|(_, k)| k.t.is_finite() && k.value.is_finite())
        .map(|(i, k)| (i, to_screen(plot, top, k.t, k.value).distance(pos)))
        .filter(|(_, d)| *d <= radius)
        .min_by(|a, b| a.1.total_cmp(&b.1))
        .map(|(i, _)| i)
}

/// The age at which `pos` touches the drawn curve (within `radius` pixels vertically), if
/// it does.
pub fn line_at(plot: Rect, top: f32, curve: &ParticleCurve, pos: Pos2, radius: f32) -> Option<f32> {
    if !(pos.x.is_finite() && pos.y.is_finite()) || pos.x < plot.left() || pos.x > plot.right() {
        return None;
    }
    let (t, _) = from_screen(plot, top, pos);
    let y = to_screen(plot, top, t, curve.evaluate(t)).y;
    ((y - pos.y).abs() <= radius).then_some(t)
}

/// Moves key `index` to `(t, value)` (clamped like [`from_screen`]) and keeps the keys in
/// time order. Returns the key's new index (it changes when the key passes a neighbour),
/// or `None` for an index out of range. Among keys with the same time the moved key goes
/// first, so dragging onto a neighbour does not make the keys flicker.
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
    Some(settle(&mut curve.keys, index, |k| k.t))
}

/// Moves `keys[index]` to its place in time order (the others are assumed sorted), first
/// among equal times. Returns its new index.
pub fn settle<K>(keys: &mut [K], mut index: usize, time: impl Fn(&K) -> f32) -> usize {
    while index > 0 && time(&keys[index - 1]) >= time(&keys[index]) {
        keys.swap(index - 1, index);
        index -= 1;
    }
    while index + 1 < keys.len() && time(&keys[index + 1]) < time(&keys[index]) {
        keys.swap(index, index + 1);
        index += 1;
    }
    index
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

/// Removes key `index` unless it is the last one left (a curve needs a key to be edited in
/// the graph). Returns whether it was removed.
pub fn remove_key(curve: &mut ParticleCurve, index: usize) -> bool {
    if curve.keys.len() <= 1 || index >= curve.keys.len() {
        return false;
    }
    curve.keys.remove(index);
    true
}

/// Curve presets offered by the editor, in menu order.
pub const PRESETS: [CurvePreset; 8] = [
    CurvePreset::Constant,
    CurvePreset::Grow,
    CurvePreset::Shrink,
    CurvePreset::FadeIn,
    CurvePreset::FadeOut,
    CurvePreset::Pulse,
    CurvePreset::EaseIn,
    CurvePreset::EaseOut,
];

/// A ready-made curve shape (values are multipliers, 1 = unchanged).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CurvePreset {
    /// 1 over the whole life.
    Constant,
    /// From 0 to 1 in a straight line.
    Grow,
    /// From 1 to 0 in a straight line.
    Shrink,
    /// Rising from 0 to 1 over the first fifth, then holding.
    FadeIn,
    /// Holding at 1, then falling to 0 over the last fifth.
    FadeOut,
    /// Rising to 1 at mid-life and back to 0.
    Pulse,
    /// Slow start, fast end.
    EaseIn,
    /// Fast start, slow end.
    EaseOut,
}

impl CurvePreset {
    /// Menu label.
    #[must_use]
    pub fn label(self) -> &'static str {
        match self {
            Self::Constant => "Constant",
            Self::Grow => "Grow",
            Self::Shrink => "Shrink",
            Self::FadeIn => "Fade in",
            Self::FadeOut => "Fade out",
            Self::Pulse => "Pulse (in and out)",
            Self::EaseIn => "Ease in",
            Self::EaseOut => "Ease out",
        }
    }

    /// The curve.
    #[must_use]
    pub fn curve(self) -> ParticleCurve {
        use CurveInterpolation::{Linear, Smooth};
        let (keys, interpolation): (&[(f32, f32)], _) = match self {
            Self::Constant => (&[(0.0, 1.0), (1.0, 1.0)], Linear),
            Self::Grow => (&[(0.0, 0.0), (1.0, 1.0)], Linear),
            Self::Shrink => (&[(0.0, 1.0), (1.0, 0.0)], Linear),
            Self::FadeIn => (&[(0.0, 0.0), (0.2, 1.0), (1.0, 1.0)], Smooth),
            Self::FadeOut => (&[(0.0, 1.0), (0.8, 1.0), (1.0, 0.0)], Smooth),
            Self::Pulse => (&[(0.0, 0.0), (0.5, 1.0), (1.0, 0.0)], Smooth),
            Self::EaseIn => (&[(0.0, 0.0), (0.6, 0.2), (1.0, 1.0)], Smooth),
            Self::EaseOut => (&[(0.0, 0.0), (0.4, 0.8), (1.0, 1.0)], Smooth),
        };
        ParticleCurve::from_keys(keys).with_interpolation(interpolation)
    }
}

/// What a drag in progress holds on to: the key's index and the scale pointer positions
/// map with (frozen, so the key does not run away while the shown scale grows).
#[derive(Clone, Copy, Debug)]
struct Drag {
    index: usize,
    top: f32,
}

/// Per-widget state kept between frames.
#[derive(Clone, Copy, Debug, Default)]
struct State {
    drag: Option<Drag>,
    selected: usize,
    /// Where the context menu was opened (the pointer is over the menu afterwards).
    menu_at: Option<Pos2>,
    /// The graph owns the keyboard (see [`track_active`]).
    active: bool,
}

/// The scale the graph shows: the curve's own, never smaller than the one a drag in
/// progress maps the pointer with (it grows while a key is dragged above it).
fn shown_top(st: &State, curve: &ParticleCurve) -> f32 {
    st.drag
        .map_or_else(|| plot_top(curve), |d| d.top.max(plot_top(curve)))
}

/// The graph. Returns true when the curve changed.
fn graph(u: &mut Ui, st: &mut State, curve: &mut ParticleCurve) -> bool {
    let width = (u.available_width() - scroll_bar_gutter(u)).max(80.0);
    let (rect, resp) = u.allocate_exact_size(egui::vec2(width, HEIGHT), Sense::click_and_drag());
    let plot = plot_rect(rect);
    track_active(u, rect, &mut st.active);
    let top = shown_top(st, curve);
    let mut changed = false;

    if resp.drag_started() {
        let origin = u.input(|i| i.pointer.press_origin());
        st.drag = origin.and_then(|p| match key_at(plot, top, &curve.keys, p, GRAB_RADIUS) {
            Some(index) => Some(Drag { index, top }),
            None => {
                // Grabbing the line adds a key on it and drags that.
                let t = line_at(plot, top, curve, p, LINE_GRAB)?;
                let index = insert_key(curve, t, curve.evaluate(t))?;
                changed = true;
                Some(Drag { index, top })
            }
        });
        if let Some(d) = st.drag {
            st.selected = d.index;
        }
    }
    if resp.dragged()
        && let (Some(d), Some(pos)) = (st.drag.as_mut(), resp.interact_pointer_pos())
    {
        let (t, v) = drag_target(plot, d.top, pos);
        match move_key(curve, d.index, t, v) {
            Some(i) => {
                d.index = i;
                st.selected = i;
                changed = true;
            }
            None => st.drag = None,
        }
    }
    if resp.drag_stopped() {
        st.drag = None;
    }
    let under = |pos: Option<Pos2>, curve: &ParticleCurve| {
        pos.and_then(|p| key_at(plot, top, &curve.keys, p, GRAB_RADIUS))
    };
    if resp.clicked() || resp.secondary_clicked() {
        if let Some(i) = under(resp.interact_pointer_pos(), curve) {
            st.selected = i;
        }
        if resp.secondary_clicked() {
            st.menu_at = resp.interact_pointer_pos();
        }
    }
    if resp.double_clicked()
        && let Some(pos) = resp.interact_pointer_pos()
    {
        match key_at(plot, top, &curve.keys, pos, GRAB_RADIUS) {
            Some(i) => changed |= remove_key(curve, i),
            None => {
                let (t, v) = from_screen(plot, top, pos);
                if let Some(i) = insert_key(curve, t, v) {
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
        let over_key = under(menu_pos, curve);
        if m.add_enabled(
            over_key.is_some() && curve.keys.len() > 1,
            egui::Button::new(format!("{}  Delete key", icons::TRASH)),
        )
        .clicked()
        {
            remove = over_key;
            m.close();
        }
        if m.add_enabled(
            curve.keys.len() < MAX_CURVE_KEYS,
            egui::Button::new(format!("{}  Add key here", icons::PLUS)),
        )
        .clicked()
        {
            add_at = menu_pos;
            m.close();
        }
    });
    if take_delete(u, st.active) {
        remove = Some(st.selected);
    }
    if let Some(i) = remove {
        changed |= remove_key(curve, i);
    }
    if let Some(pos) = add_at {
        let (t, _) = from_screen(plot, top, pos);
        if let Some(i) = insert_key(curve, t, curve.evaluate(t)) {
            st.selected = i;
            changed = true;
        }
    }
    st.selected = st.selected.min(curve.keys.len().saturating_sub(1));

    let hover = resp.hover_pos();
    let hovered_key = st.drag.map(|d| d.index).or_else(|| under(hover, curve));
    if st.drag.is_some() {
        u.ctx().set_cursor_icon(CursorIcon::Grabbing);
    } else if hovered_key.is_some()
        || hover.is_some_and(|p| line_at(plot, top, curve, p, LINE_GRAB).is_some())
    {
        u.ctx().set_cursor_icon(CursorIcon::Grab);
    }
    paint(
        u,
        rect,
        plot,
        shown_top(st, curve),
        curve,
        hovered_key,
        st.selected,
        st.active,
    );
    if changed {
        u.ctx().request_repaint();
    }
    changed
}

/// Paints the graph: background, grid, the value-1 guide, the curve and its keys.
#[allow(clippy::too_many_arguments)]
fn paint(
    u: &Ui,
    rect: Rect,
    plot: Rect,
    top: f32,
    curve: &ParticleCurve,
    hovered: Option<usize>,
    selected: usize,
    focused: bool,
) {
    let p = u.painter_at(rect);
    p.rect_filled(rect, 3.0, PALETTE.bg_deep);
    if focused {
        p.rect_stroke(
            rect.shrink(0.5),
            3.0,
            egui::Stroke::new(1.0, PALETTE.accent.gamma_multiply(0.5)),
            egui::StrokeKind::Inside,
        );
    }
    let grid = egui::Stroke::new(1.0, PALETTE.text_dim.gamma_multiply(0.15));
    for i in 1..4 {
        let x = plot.left() + plot.width() * i as f32 / 4.0;
        p.vline(x, plot.y_range(), grid);
    }
    p.hline(plot.x_range(), plot.bottom(), grid);
    // Guide line at value 1 (no change).
    let y = to_screen(plot, top, 0.0, 1.0).y;
    p.hline(
        plot.x_range(),
        y,
        egui::Stroke::new(1.0, PALETTE.text_dim.gamma_multiply(0.35)),
    );
    let points: Vec<Pos2> = (0..=64)
        .map(|i| {
            let t = i as f32 / 64.0;
            to_screen(plot, top, t, curve.evaluate(t))
        })
        .collect();
    p.add(egui::Shape::line(
        points,
        egui::Stroke::new(1.5, PALETTE.accent),
    ));
    for (i, k) in curve.keys.iter().enumerate() {
        if !(k.t.is_finite() && k.value.is_finite()) {
            continue;
        }
        let c = to_screen(plot, top, k.t, k.value);
        let hot = hovered == Some(i);
        if selected == i {
            p.circle_stroke(c, 7.0, egui::Stroke::new(1.5, PALETTE.accent));
        }
        p.circle_filled(
            c,
            if hot { 5.5 } else { 4.5 },
            if hot || selected == i {
                PALETTE.accent
            } else {
                PALETTE.text
            },
        );
    }
    p.text(
        rect.left_top() + egui::vec2(3.0, 1.0),
        egui::Align2::LEFT_TOP,
        format!("{top}"),
        egui::FontId::proportional(10.0),
        PALETTE.text_dim,
    );
}

/// Toolbar buttons that step the selection through `n` keys (‹ ›) and delete the selected
/// key (disabled for the last one). Returns true when delete was clicked. Shared with the
/// gradient editor; they sit in the wrapping toolbar, not in the key row, so the row fits
/// a narrow inspector.
pub(super) fn key_nav(u: &mut Ui, selected: &mut usize, n: usize) -> bool {
    let i = *selected;
    if u.add_enabled(i > 0, egui::Button::new("‹").small())
        .on_hover_text("Previous key")
        .clicked()
    {
        *selected = i - 1;
    }
    if u.add_enabled(i + 1 < n, egui::Button::new("›").small())
        .on_hover_text("Next key")
        .clicked()
    {
        *selected = i + 1;
    }
    u.add_enabled(n > 1, egui::Button::new(icons::TRASH).small())
        .on_hover_text("Delete the selected key (or select it and press Delete)")
        .clicked()
}

/// The selected key's row: its age and value.
fn key_row(u: &mut Ui, st: &mut State, curve: &mut ParticleCurve, axis: KeyAxis) -> bool {
    let mut changed = false;
    let n = curve.keys.len();
    let Some(mut key) = curve.keys.get(st.selected).copied() else {
        return false;
    };
    let i = st.selected;
    let mut commit = false;
    widgets::row(u, &format!("Key {}/{n}", i + 1), |u| {
        let r = widgets::drag_f32(u, &mut key.t, 0.01, 0.0..=1.0).on_hover_text(axis.time_tip());
        changed |= r.changed();
        // Re-sorted when the edit ends, so the row does not jump while dragging the number.
        commit |= r.drag_stopped() || r.lost_focus();
        changed |= widgets::drag_f32(u, &mut key.value, 0.01, 0.0..=MAX_KEY_VALUE)
            .on_hover_text(axis.value_tip())
            .changed();
    });
    if changed && let Some(k) = curve.keys.get_mut(i) {
        k.t = if key.t.is_finite() {
            key.t.clamp(0.0, 1.0)
        } else {
            0.0
        };
        k.value = if key.value.is_finite() {
            key.value.clamp(0.0, MAX_KEY_VALUE)
        } else {
            0.0
        };
    }
    if commit {
        st.selected = settle(&mut curve.keys, i, |k| k.t);
        changed = true;
    }
    changed
}

/// The whole curve editor of a curve over particle age: graph, toolbar (interpolation,
/// presets, add) and the selected key's row. Returns true when the curve changed.
pub fn curve_editor(u: &mut Ui, salt: (&str, u64), curve: &mut ParticleCurve) -> bool {
    curve_editor_along(u, salt, curve, KeyAxis::Age)
}

/// [`curve_editor`] for a curve whose times mean `axis`.
pub fn curve_editor_along(
    u: &mut Ui,
    salt: (&str, u64),
    curve: &mut ParticleCurve,
    axis: KeyAxis,
) -> bool {
    let id = u.make_persistent_id(("curve_editor", salt));
    let mut st: State = u.data(|d| d.get_temp(id)).unwrap_or_default();
    let mut changed = false;
    u.push_id(id, |u| {
        changed |= graph(u, &mut st, curve);
        u.horizontal_wrapped(|u| {
            let mut mode = CurveInterpolation::ALL
                .iter()
                .position(|m| *m == curve.interpolation)
                .unwrap_or(0);
            egui::ComboBox::from_id_salt(("interp", salt))
                .selected_text(curve.interpolation.label())
                .truncate()
                .width(76.0)
                .show_ui(u, |u| {
                    for (i, m) in CurveInterpolation::ALL.iter().enumerate() {
                        if u.selectable_label(mode == i, m.label()).clicked() && mode != i {
                            mode = i;
                            curve.interpolation = *m;
                            changed = true;
                        }
                    }
                })
                .response
                .on_hover_text("Linear: straight between keys. Smooth: eases through them without overshooting.");
            u.menu_button(format!("{}  Presets", icons::SPARKLE), |m| {
                for preset in PRESETS {
                    if m.button(preset.label()).clicked() {
                        *curve = preset.curve();
                        st.selected = 0;
                        changed = true;
                        m.close();
                    }
                }
            });
            let full = curve.keys.len() >= MAX_CURVE_KEYS;
            if u.add_enabled(
                !full,
                egui::Button::new(format!("{}  Key", icons::PLUS)).small(),
            )
            .on_hover_text("Add a key in the widest gap")
            .clicked()
            {
                let times: Vec<f32> = curve.keys.iter().map(|k| k.t).collect();
                let t = super::inspector_vfx::new_key_time(&times);
                if let Some(i) = insert_key(curve, t, curve.evaluate(t)) {
                    st.selected = i;
                    changed = true;
                }
            }
            if !curve.keys.is_empty() && key_nav(u, &mut st.selected, curve.keys.len()) {
                changed |= remove_key(curve, st.selected);
                st.selected = st.selected.min(curve.keys.len().saturating_sub(1));
            }
        });
        if curve.keys.is_empty() {
            if u.button(format!("{}  Add a key", icons::PLUS)).clicked() {
                changed |= insert_key(curve, 0.0, 1.0).is_some();
            }
        } else {
            changed |= key_row(u, &mut st, curve, axis);
        }
        widgets::hint(
            u,
            "Drag keys or the line · double-click adds or removes · right-click for more",
        );
    });
    u.data_mut(|d| d.insert_temp(id, st));
    changed
}

#[cfg(test)]
mod tests {
    use super::*;

    fn plot() -> Rect {
        Rect::from_min_size(egui::pos2(10.0, 20.0), egui::vec2(200.0, 64.0))
    }

    #[test]
    fn drags_above_the_plot_keep_growing_the_value() {
        let p = plot();
        // Inside the plot: the pointer's value.
        let (t, v) = drag_target(p, 2.0, egui::pos2(p.center().x, p.center().y));
        assert!((t - 0.5).abs() < 1e-5 && (v - 1.0).abs() < 1e-5, "{t} {v}");
        // At the top edge: the scale; one plot height above: twice that, then four times.
        let at = |y: f32| drag_target(p, 2.0, egui::pos2(p.center().x, y)).1;
        assert!((at(p.top()) - 2.0).abs() < 1e-4);
        assert!((at(p.top() - p.height()) - 4.0).abs() < 1e-3);
        assert!((at(p.top() - 2.0 * p.height()) - 8.0).abs() < 1e-3);
        // Bounded, and never negative or non-finite.
        assert_eq!(at(-1.0e9), MAX_KEY_VALUE);
        assert_eq!(at(p.bottom() + 50.0), 0.0);
        assert_eq!(
            drag_target(p, 2.0, egui::pos2(f32::NAN, f32::NAN)),
            (0.0, 0.0)
        );
    }

    #[test]
    fn key_tooltips_name_what_the_time_means() {
        // Regression: Width over trail said "Particle age".
        assert!(KeyAxis::Age.time_tip().contains("age"));
        assert!(KeyAxis::Trail.time_tip().contains("trail"));
        assert!(!KeyAxis::Trail.time_tip().contains("age"));
        assert!(!KeyAxis::Trail.value_tip().contains("age"));
        assert!(KeyAxis::Cycle.time_tip().contains("cycle"));
        assert!(!KeyAxis::Cycle.value_tip().contains("age"));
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
    fn the_plot_keeps_end_keys_inside_the_widget() {
        let widget = Rect::from_min_size(egui::pos2(0.0, 0.0), egui::vec2(300.0, HEIGHT));
        let p = plot_rect(widget);
        for (t, v) in [(0.0, 0.0), (1.0, 1.0)] {
            let c = to_screen(p, 1.0, t, v);
            // The largest dot (5.5 px, hovered) is drawn whole.
            assert!(widget.shrink(5.5).contains(c), "{t},{v}: {c:?}");
            // Horizontally the whole grab radius is inside, clear of the edges.
            assert!(c.x - widget.left() >= GRAB_RADIUS && widget.right() - c.x >= GRAB_RADIUS);
        }
    }

    #[test]
    fn screen_mapping_round_trips() {
        let r = plot();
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
        assert_eq!(to_screen(r, 2.0, f32::NAN, f32::NAN), r.left_bottom());
    }

    #[test]
    fn keys_are_hit_within_the_grab_radius() {
        let r = plot();
        let c = ParticleCurve::from_keys(&[(0.0, 1.0), (0.5, 0.5), (1.0, f32::NAN)]);
        let k1 = to_screen(r, 1.0, 0.5, 0.5);
        assert_eq!(key_at(r, 1.0, &c.keys, k1, GRAB_RADIUS), Some(1));
        assert_eq!(
            key_at(r, 1.0, &c.keys, k1 + egui::vec2(6.0, 0.0), GRAB_RADIUS),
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
    fn the_line_is_hit_where_it_is_drawn() {
        let r = plot();
        let c = ParticleCurve::from_keys(&[(0.0, 0.0), (1.0, 1.0)]);
        let on = to_screen(r, 1.0, 0.25, 0.25);
        let t = line_at(r, 1.0, &c, on + egui::vec2(0.0, 4.0), LINE_GRAB).unwrap();
        assert!((t - 0.25).abs() < 1e-5);
        assert_eq!(
            line_at(r, 1.0, &c, on + egui::vec2(0.0, 20.0), LINE_GRAB),
            None
        );
        assert_eq!(
            line_at(r, 1.0, &c, egui::pos2(r.left() - 5.0, on.y), LINE_GRAB),
            None
        );
        assert_eq!(
            line_at(r, 1.0, &c, egui::pos2(f32::NAN, 0.0), LINE_GRAB),
            None
        );
    }

    #[test]
    fn moving_a_key_past_a_neighbour_follows_it() {
        let mut c = ParticleCurve::from_keys(&[(0.0, 1.0), (0.5, 0.5), (1.0, 0.0)]);
        assert_eq!(move_key(&mut c, 0, 0.75, 2.0), Some(1));
        let times: Vec<f32> = c.keys.iter().map(|k| k.t).collect();
        assert_eq!(times, vec![0.5, 0.75, 1.0]);
        assert_eq!(c.keys[1].value, 2.0);
        // Onto a neighbour's time: the dragged key stays in front.
        assert_eq!(move_key(&mut c, 1, 7.0, 1e6), Some(1));
        assert_eq!(c.keys[1].t, 1.0);
        assert_eq!(c.keys[1].value, MAX_KEY_VALUE);
        assert_eq!(c.keys[2].value, 0.0);
        assert_eq!(
            move_key(&mut c, 2, 1.0, 0.5),
            Some(1),
            "front from the right too"
        );
        // Bad input is sanitised.
        assert_eq!(move_key(&mut c, 1, f32::NAN, f32::NAN), Some(0));
        assert_eq!((c.keys[0].t, c.keys[0].value), (0.0, 0.0));
        assert_eq!(move_key(&mut c, 9, 0.0, 0.0), None);
        assert!(c.keys.is_sorted_by(|a, b| a.t <= b.t));
    }

    #[test]
    fn inserting_and_removing_keep_order_and_limits() {
        let mut c = ParticleCurve::from_keys(&[(0.0, 1.0), (1.0, 0.0)]);
        assert_eq!(insert_key(&mut c, 0.5, 3.0), Some(1));
        assert_eq!(c.keys[1], CurveKey { t: 0.5, value: 3.0 });
        while c.keys.len() < MAX_CURVE_KEYS {
            assert!(insert_key(&mut c, 0.25, 1.0).is_some());
        }
        assert_eq!(insert_key(&mut c, 0.1, 1.0), None);
        assert!(c.keys.is_sorted_by(|a, b| a.t <= b.t));
        assert!(!remove_key(&mut c, 99));
        while c.keys.len() > 1 {
            assert!(remove_key(&mut c, 0));
        }
        assert!(!remove_key(&mut c, 0), "the last key stays");
    }

    #[test]
    fn presets_are_valid_and_shaped_as_named() {
        for p in PRESETS {
            let c = p.curve();
            assert!(c.keys.len() >= 2 && c.keys.len() <= MAX_CURVE_KEYS, "{p:?}");
            assert!(c.keys.is_sorted_by(|a, b| a.t <= b.t), "{p:?}");
            assert!(!p.label().is_empty());
            for i in 0..=20 {
                let v = c.evaluate(i as f32 / 20.0);
                assert!((0.0..=1.0).contains(&v), "{p:?} stays in 0..1: {v}");
            }
        }
        let at = |p: CurvePreset, t| p.curve().evaluate(t);
        assert!(at(CurvePreset::Grow, 0.0) < at(CurvePreset::Grow, 1.0));
        assert!(at(CurvePreset::Shrink, 0.0) > at(CurvePreset::Shrink, 1.0));
        assert!(at(CurvePreset::Pulse, 0.5) > at(CurvePreset::Pulse, 0.1));
        assert!(at(CurvePreset::EaseIn, 0.5) < 0.5 && at(CurvePreset::EaseOut, 0.5) > 0.5);
    }
}
