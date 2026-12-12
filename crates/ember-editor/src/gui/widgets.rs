//! Reusable editor widgets: property rows with an aligned label column,
//! axis-coloured vector editors, icon buttons, section headers and search
//! fields.
//!
//! Panels build their UI from these pieces instead of raw egui calls so that
//! spacing, alignment, colours and interaction details stay identical across
//! the inspector, the world settings and every dialog.

use egui::{
    Align, Color32, CornerRadius, DragValue, Layout, Response, RichText, Sense, Stroke, Ui,
    WidgetText,
};
use ember_runtime::core::glam::{Vec3, Vec4};

use super::theme::{self, LABEL_WIDTH, PALETTE, ROW_HEIGHT};

/// A label-left, editor-right property row. The label column has a fixed
/// width so values line up down the whole panel; long labels are truncated
/// with the full text in the tooltip.
pub fn row<R>(ui: &mut Ui, label: &str, add: impl FnOnce(&mut Ui) -> R) -> R {
    row_with_tip(ui, label, None, add)
}

/// The prefab overrides of the component card being drawn: rows whose
/// label names an overridden field are marked in the prefab colour and
/// their label's context menu applies or reverts that field alone (Unity's
/// per-property prefab menu). Set by the inspector around each card.
#[derive(Clone, Debug, Default)]
pub struct OverrideRows {
    /// (row label in lower case, override path).
    pub fields: Vec<(String, String)>,
    /// What a row's menu chose: (override path, apply rather than revert).
    pub picked: Option<(String, bool)>,
}

fn next_row_tip_id() -> egui::Id {
    egui::Id::unique("ember_next_row_tip")
}

fn card_id() -> egui::Id {
    egui::Id::unique("ember_card_component")
}

/// The tooltip the next property row's label shows when its caller gives
/// none (the generic inspector sets each field's, see
/// [`super::field_docs`]); `None` clears it.
pub fn set_next_row_tip(ctx: &egui::Context, tip: Option<&'static str>) {
    ctx.data_mut(|d| match tip {
        Some(t) => {
            d.insert_temp(next_row_tip_id(), t);
        }
        None => d.remove::<&'static str>(next_row_tip_id()),
    });
}

/// The component whose card is being drawn (its JSON name), or `None`:
/// rows of hand-made component inspectors find their tooltip from it and
/// their label ("Cell size" → `cell_size`, see [`super::field_docs`]).
pub fn set_card_component(ctx: &egui::Context, component: Option<&'static str>) {
    ctx.data_mut(|d| match component {
        Some(c) => {
            d.insert_temp(card_id(), c);
        }
        None => d.remove::<&'static str>(card_id()),
    });
}

/// The tooltip for a row labelled `label` that was given none: the one
/// set for it by [`set_next_row_tip`] (taken), else the documented field
/// of the current card's component the label names.
fn implicit_row_tip(ctx: &egui::Context, label: &str) -> Option<&'static str> {
    if let Some(t) = ctx.data_mut(|d| d.remove_temp::<&'static str>(next_row_tip_id())) {
        return Some(t);
    }
    let card = ctx.data(|d| d.get_temp::<&'static str>(card_id()))?;
    super::field_docs::label_doc(card, label)
}

fn override_rows_id() -> egui::Id {
    egui::Id::unique("ember_override_rows")
}

/// Installs (or with `None` clears) the override rows of the card drawn next.
pub fn set_override_rows(ctx: &egui::Context, rows: Option<OverrideRows>) {
    ctx.data_mut(|d| match rows {
        Some(r) => {
            d.insert_temp(override_rows_id(), r);
        }
        None => d.remove::<OverrideRows>(override_rows_id()),
    });
}

/// Takes the apply/revert a row's menu chose, if any.
pub fn take_override_pick(ctx: &egui::Context) -> Option<(String, bool)> {
    ctx.data_mut(|d| {
        d.get_temp_mut_or_default::<OverrideRows>(override_rows_id())
            .picked
            .take()
    })
}

/// The override path of the row labelled `label`, if it is overridden.
fn overridden_path(ctx: &egui::Context, label: &str) -> Option<String> {
    let rows = ctx.data(|d| d.get_temp::<OverrideRows>(override_rows_id()))?;
    let key = label.trim_end_matches("  ≠").trim().to_lowercase();
    rows.fields
        .iter()
        .find(|(name, _)| *name == key)
        .map(|(_, path)| path.clone())
}

/// [`row`] with a hover explanation on the label.
pub fn row_with_tip<R>(
    ui: &mut Ui,
    label: &str,
    tip: Option<&str>,
    add: impl FnOnce(&mut Ui) -> R,
) -> R {
    let lw = label_width(ui.available_width());
    super::settings_search::record(ui.ctx(), label, tip);
    let flash = super::settings_search::reserve(ui, label);
    let tip = tip.or_else(|| implicit_row_tip(ui.ctx(), label));
    let overridden = overridden_path(ui.ctx(), label);
    let mixed_mask = super::mixed::row_mask(ui.ctx(), label);
    // Widgets in the row get ids from the row's label, not from their
    // position, so rows appearing above never hand focus or typed text to
    // another field (see `stable_ids`).
    let scope = super::stable_ids::row_scope(ui, label);
    let r = ui.horizontal(|ui| {
        ui.set_min_height(ROW_HEIGHT);
        let sense = if overridden.is_some() {
            Sense::click()
        } else {
            Sense::hover()
        };
        let (rect, resp) = ui.allocate_exact_size(egui::vec2(lw, ROW_HEIGHT), sense);
        let label_color = if overridden.is_some() {
            // An overridden prefab field: a bar at the edge, like Unity.
            ui.painter().rect_filled(
                egui::Rect::from_min_size(
                    egui::pos2(rect.min.x - 5.0, rect.min.y + 3.0),
                    egui::vec2(2.0, rect.height() - 6.0),
                ),
                CornerRadius::ZERO,
                PALETTE.prefab,
            );
            PALETTE.prefab
        } else if mixed_mask != 0 {
            super::reflect::MIXED
        } else {
            PALETTE.text_dim
        };
        if let Some(path) = &overridden {
            resp.context_menu(|m| {
                let mut pick = None;
                if m.button(format!("{}  Apply to prefab", super::icons::ARROW_FAT_UP))
                    .on_hover_text("Write this value into the prefab (updates all instances)")
                    .clicked()
                {
                    pick = Some((path.clone(), true));
                }
                if m.button(format!(
                    "{}  Revert to prefab",
                    super::icons::ARROW_COUNTER_CLOCKWISE
                ))
                .on_hover_text("Back to the prefab's value")
                .clicked()
                {
                    pick = Some((path.clone(), false));
                }
                if let Some(p) = pick {
                    m.ctx().data_mut(|d| {
                        d.get_temp_mut_or_default::<OverrideRows>(override_rows_id())
                            .picked = Some(p);
                    });
                    m.close();
                }
            });
        }
        // The Simple view's plainer name, drawn only: ids, overrides and
        // mixed marks above still key on the real label.
        let shown = super::simple_mode::display_label(ui.ctx(), label);
        let galley = ui.painter().layout(
            shown.to_string(),
            egui::FontId::proportional(theme::BODY_SIZE - 0.5),
            label_color,
            lw - 6.0,
        );
        let truncated = galley.rows.len() > 1;
        let text_pos = egui::pos2(rect.min.x, rect.center().y - galley.rows[0].height() / 2.0);
        if truncated {
            let one = ui.painter().layout_no_wrap(
                ellipsize(&shown, lw - 6.0, ui),
                egui::FontId::proportional(theme::BODY_SIZE - 0.5),
                label_color,
            );
            ui.painter().galley(text_pos, one, label_color);
        } else {
            ui.painter().galley(text_pos, galley, label_color);
        }
        let resp = if overridden.is_some() {
            resp.on_hover_text("Overridden in this prefab instance: right-click to apply or revert")
        } else {
            resp
        };
        let resp = if mixed_mask != 0 {
            resp.on_hover_text(super::mixed::TIP)
        } else {
            resp
        };
        match (tip, truncated) {
            (Some(t), _) => {
                resp.on_hover_text(format!("{shown}\n\n{t}"));
            }
            (None, true) => {
                resp.on_hover_text(shown.as_ref());
            }
            _ => {}
        }
        let guard = super::mixed::begin_row(ui.ctx(), label, mixed_mask);
        let inner = ui
            .scope_builder(
                egui::UiBuilder::new()
                    .scope_id(scope)
                    .layout(Layout::left_to_right(Align::Center)),
                add,
            )
            .inner;
        super::mixed::end_row(ui.ctx(), guard);
        inner
    });
    if let Some(slot) = flash {
        super::settings_search::paint(ui, slot, r.response.rect);
    }
    r.inner
}

/// Room the value side of a row needs: three compact XYZ fields.
pub const VALUE_MIN_WIDTH: f32 = 182.0;

/// Width of the label column of a property row in a panel `available`
/// points wide: up to 48 % of the row while the values keep
/// [`VALUE_MIN_WIDTH`], at least 72 and at most [`LABEL_WIDTH`], so labels
/// such as "Linear damping" or "Chromatic aberration" fit in an inspector
/// at 1366×768 without pushing the XYZ fields out of the panel.
pub fn label_width(available: f32) -> f32 {
    if available.is_finite() {
        (available * 0.48)
            .min(available - VALUE_MIN_WIDTH)
            .clamp(72.0, LABEL_WIDTH)
    } else {
        LABEL_WIDTH
    }
}

/// `text` laid out in at most `rows` rows of `width` points, ending in "…"
/// when it does not fit (file names in tiles and asset fields).
pub fn clipped_galley(
    painter: &egui::Painter,
    text: &str,
    font: egui::FontId,
    color: Color32,
    width: f32,
    rows: usize,
) -> std::sync::Arc<egui::Galley> {
    let mut job = egui::text::LayoutJob::simple(text.to_string(), font, color, width.max(8.0));
    job.wrap.max_rows = rows.max(1);
    job.wrap.break_anywhere = true;
    job.wrap.overflow_character = Some('…');
    painter.layout_job(job)
}

/// `text` cut to at most `max` characters by replacing its middle with
/// "…", keeping more of the end: a long folder path keeps its root and the
/// folders that tell it apart (show the whole path on hover).
pub fn elide_middle(text: &str, max: usize) -> String {
    let n = text.chars().count();
    if n <= max || max < 5 {
        return text.to_string();
    }
    let keep = max - 1;
    let head = keep / 3;
    let tail = keep - head;
    let start: String = text.chars().take(head).collect();
    let end: String = text.chars().skip(n - tail).collect();
    format!("{start}…{end}")
}

/// How many characters of a path the dialogs show before eliding its
/// middle.
pub const PATH_CHARS: usize = 56;

/// A path as dialogs show it: [`elide_middle`] at [`PATH_CHARS`].
pub fn short_path(path: &std::path::Path) -> String {
    elide_middle(&path.display().to_string(), PATH_CHARS)
}

fn ellipsize(text: &str, width: f32, ui: &Ui) -> String {
    let font = egui::FontId::proportional(theme::BODY_SIZE - 0.5);
    let mut s = text.to_string();
    while s.chars().count() > 1 {
        let w = ui
            .painter()
            .layout_no_wrap(format!("{s}…"), font.clone(), Color32::WHITE)
            .size()
            .x;
        if w <= width {
            return format!("{s}…");
        }
        s.pop();
    }
    s
}

/// Number of decimals shown for a drag value: enough to see the value but
/// trailing zeros are dropped, so `1.5000` displays as `1.5`.
pub fn decimals(speed: f64) -> usize {
    if speed >= 1.0 {
        1
    } else if speed >= 0.05 {
        2
    } else {
        3
    }
}

/// The most decimals (at most `wanted`) with which `v` fits a number
/// field `width` points wide in `ui`'s button font.
pub fn fit_decimals(ui: &Ui, v: f32, wanted: usize, width: f32) -> usize {
    let font = egui::TextStyle::Button.resolve(ui.style());
    let room = width - 2.0 * ui.spacing().button_padding.x;
    let mut d = wanted;
    while d > 0 {
        let text = format!("{v:.d$}");
        let w = ui
            .painter()
            .layout_no_wrap(text, font.clone(), Color32::WHITE)
            .size()
            .x;
        if w <= room {
            break;
        }
        d -= 1;
    }
    d
}

/// `x` with `decimals` decimals, never "-0.00": a value that rounds to
/// zero shows without a sign (a wall rotated back by float noise is at 0,
/// not at minus 0; Unity and Godot show 0 too).
pub fn fixed(x: f64, decimals: usize) -> String {
    let text = format!("{x:.decimals$}");
    match text.strip_prefix('-') {
        Some(rest) if rest.chars().all(|c| c == '0' || c == '.') => rest.to_string(),
        _ => text,
    }
}

/// The `f64` written as the shortest decimal that reads back as `x`: an
/// edit made with an `f32` widget stores `0.6`, not `0.6000000238418579`,
/// in an `f64` value (script fields), so scene files stay readable.
pub fn short_f64(x: f32) -> f64 {
    format!("{x}").parse().unwrap_or(f64::from(x))
}

/// A float drag value with consistent formatting. The range limits what the user enters;
/// a stored value outside it is shown as it is and never rewritten just by being displayed
/// (egui would clamp it and report a change, saving an edit nobody made).
pub fn drag_f32(
    ui: &mut Ui,
    v: &mut f32,
    speed: f64,
    range: std::ops::RangeInclusive<f32>,
) -> Response {
    let d = decimals(speed);
    let mixed = super::mixed::next_field(ui);
    add_number(
        ui,
        DragValue::new(v)
            .speed(speed)
            .range(range)
            .clamp_existing_to_range(false)
            .fixed_decimals(d)
            .custom_formatter(move |x, _| fixed(x, d))
            .update_while_editing(false)
            .custom_parser(parse_finite),
        (mixed != 0).then_some(mixed),
    )
}

/// Adds a number field in a property row, showing a mixed value as "—" (see
/// [`add_number`]; the row's fields are counted as vector axes).
pub fn number(ui: &mut Ui, dv: DragValue<'_>) -> Response {
    let m = super::mixed::next_field(ui);
    add_number(ui, dv, (m != 0).then_some(m))
}

/// Adds a number field. When `mixed` names the axes of a field whose value differs
/// between the selected objects it shows [`super::mixed::DASH`] instead of the
/// primary's number, and a value typed or dragged into it is reported
/// ([`super::mixed::touch`]): typing the primary's own value still sets it on all.
pub fn add_number(ui: &mut Ui, dv: DragValue<'_>, mixed: Option<u8>) -> Response {
    let Some(mask) = mixed else {
        return ui.add(dv);
    };
    let typed = std::rc::Rc::new(std::cell::Cell::new(false));
    let seen = typed.clone();
    let mut r = ui.add(
        dv.custom_formatter(|_, _| super::mixed::DASH.to_string())
            .custom_parser(move |t| {
                let v = parse_finite(t);
                if v.is_some() {
                    seen.set(true);
                }
                v
            }),
    );
    if typed.get() {
        super::mixed::touch(ui, mask, true);
        r.mark_changed();
    } else if r.changed() {
        super::mixed::touch(ui, mask, false);
    }
    r
}

/// Adds a slider; a mixed value shows [`super::mixed::DASH`] in its number field
/// (see [`add_number`]).
pub fn add_slider(ui: &mut Ui, s: egui::Slider<'_>) -> Response {
    if super::mixed::current(ui) != super::mixed::ALL {
        return ui.add(s);
    }
    let typed = std::rc::Rc::new(std::cell::Cell::new(false));
    let seen = typed.clone();
    let mut r = ui.add(
        s.custom_formatter(|_, _| super::mixed::DASH.to_string())
            .custom_parser(move |t| {
                let v = parse_finite(t);
                if v.is_some() {
                    seen.set(true);
                }
                v
            }),
    );
    if typed.get() {
        super::mixed::touch(ui, super::mixed::ALL, true);
        r.mark_changed();
    } else if r.changed() {
        super::mixed::touch(ui, super::mixed::ALL, false);
    }
    r
}

/// A checkbox without text that shows a mixed value as indeterminate; clicking a
/// mixed box turns it on for every selected object.
pub fn checkbox(ui: &mut Ui, v: &mut bool) -> Response {
    let mixed = super::mixed::current(ui) == super::mixed::ALL;
    let mut r = ui.add(egui::Checkbox::without_text(v).indeterminate(mixed));
    if mixed && r.changed() {
        *v = true;
        super::mixed::touch(ui, super::mixed::ALL, false);
        r.mark_changed();
    }
    r
}

/// Parses a typed number like egui does (whitespace ignored, `−` read as `-`), refusing
/// `NaN` and infinities: egui would clamp those to an end of the range, so typing `nan`
/// set a value to its maximum. A refused entry leaves the value unchanged.
pub fn parse_finite(text: &str) -> Option<f64> {
    let text: String = text
        .chars()
        .filter(|c| !c.is_whitespace())
        .map(|c| if c == '\u{2212}' { '-' } else { c })
        .collect();
    text.parse::<f64>().ok().filter(|v| v.is_finite())
}

/// A slider that clamps what the user enters but leaves an existing out-of-range value
/// alone (see [`drag_f32`]).
pub fn slider(v: &mut f32, range: std::ops::RangeInclusive<f32>) -> egui::Slider<'_> {
    egui::Slider::new(v, range).clamping(egui::SliderClamping::Edits)
}

/// A float property row.
pub fn f32_row(
    ui: &mut Ui,
    label: &str,
    v: &mut f32,
    speed: f64,
    range: std::ops::RangeInclusive<f32>,
) -> bool {
    row(ui, label, |ui| drag_f32(ui, v, speed, range).changed())
}

/// A float row edited with a slider (for bounded 0..1-style values).
pub fn slider_row(
    ui: &mut Ui,
    label: &str,
    v: &mut f32,
    range: std::ops::RangeInclusive<f32>,
) -> bool {
    row(ui, label, |ui| {
        ui.spacing_mut().slider_width = (ui.available_width() - 72.0).max(40.0);
        add_slider(ui, slider(v, range).max_decimals(3)).changed()
    })
}

/// A checkbox row (label on the left like every other property).
pub fn bool_row(ui: &mut Ui, label: &str, v: &mut bool) -> bool {
    row(ui, label, |ui| checkbox(ui, v).changed())
}

/// A single-line text row.
pub fn text_row(ui: &mut Ui, label: &str, v: &mut String) -> bool {
    row(ui, label, |ui| text_field(ui, v))
}

/// A single-line text field; a mixed value shows empty with a "—" hint and is only
/// written when the user types in it.
pub fn text_field(ui: &mut Ui, v: &mut String) -> bool {
    if super::mixed::current(ui) != super::mixed::ALL {
        return ui
            .add(egui::TextEdit::singleline(v).desired_width(f32::INFINITY))
            .changed();
    }
    let buf_id = ui.scope_id().with("ember_mixed_text");
    let mut buf: String = ui.data(|d| d.get_temp(buf_id)).unwrap_or_default();
    let r = ui.add(
        egui::TextEdit::singleline(&mut buf)
            .hint_text(super::mixed::DASH)
            .desired_width(f32::INFINITY),
    );
    ui.data_mut(|d| d.insert_temp(buf_id, buf.clone()));
    if r.changed() {
        *v = buf;
        super::mixed::touch(ui, super::mixed::ALL, true);
        return true;
    }
    false
}

/// One axis component of a vector editor: a coloured axis letter followed
/// by a drag value. Dragging on the letter scrubs the value too, like in
/// Unity.
fn axis_field(
    ui: &mut Ui,
    (axis, index): (&str, u8),
    color: Color32,
    v: &mut f32,
    speed: f64,
    width: f32,
) -> bool {
    let mask = super::mixed::current(ui);
    let mixed = super::mixed::axis_mixed(mask, index);
    let (rect, resp) = ui.allocate_exact_size(egui::vec2(14.0, ROW_HEIGHT - 2.0), Sense::DRAG);
    ui.painter()
        .rect_filled(rect, CornerRadius::same(3), color.gamma_multiply(0.85));
    ui.painter().text(
        rect.center(),
        egui::Align2::CENTER_CENTER,
        axis,
        egui::FontId::new(11.0, theme::bold_family()),
        Color32::WHITE,
    );
    let mut changed = false;
    if resp.dragged() {
        let dx = resp.drag_delta().x;
        if dx != 0.0 {
            *v += dx * speed as f32;
            changed = true;
            if mixed {
                super::mixed::touch(ui, 1 << index, false);
            }
        }
    }
    let resp = resp.on_hover_cursor(egui::CursorIcon::ResizeHorizontal);
    let _ = resp;
    ui.add_space(-4.0);
    changed |= narrow_drag_value(ui, v, speed, width, mixed.then_some(1 << index));
    changed
}

/// A number field `width` points wide. In a narrow panel it *shows* fewer
/// decimals so the number fits instead of running past the panel's edge,
/// but the value keeps its precision: while the field is typed in or
/// dragged it uses the full decimals (egui writes the field's text back
/// when it loses focus, and rounds drags to the decimals it uses).
///
/// Clicking the field selects its whole text, so typing replaces the value (egui
/// selects the text it showed on the click, which in a narrow field had fewer
/// decimals than the text it then edits: typing `8` into `4.00` gave `80`).
fn narrow_drag_value(ui: &mut Ui, v: &mut f32, speed: f64, width: f32, mixed: Option<u8>) -> bool {
    let full = decimals(speed);
    let layout = Layout::centered_and_justified(ui.layout().main_dir());
    ui.allocate_ui_with_layout(egui::vec2(width, ROW_HEIGHT - 2.0), layout, |u| {
        // The id the drag value will take, to see whether it is in use.
        let id = u.next_auto_id();
        let focused = u.memory(|m| m.has_focus(id));
        let in_use = focused || u.ctx().is_being_dragged(id);
        let shown = if in_use {
            full
        } else {
            fit_decimals(u, *v, full, width)
        };
        let r = add_number(
            u,
            DragValue::new(v)
                .speed(speed)
                .fixed_decimals(full)
                .custom_formatter(move |x, _| fixed(x, shown))
                .custom_parser(parse_finite)
                .update_while_editing(false),
            mixed,
        );
        let text = match mixed {
            Some(_) => super::mixed::DASH.to_string(),
            None => fixed(f64::from(*v), full),
        };
        select_all_after_click(u, id, focused, &r, text.chars().count());
        r
    })
    .inner
    .changed()
}

/// After a click gave the number field `id` the keyboard focus, selects all of the
/// text it edits on the next frame (whatever decimals the edited text shows).
pub fn select_all_after_click(
    ui: &Ui,
    id: egui::Id,
    was_focused: bool,
    r: &Response,
    text_len: usize,
) {
    let pending = id.with("ember_select_all");
    let focused = ui.memory(|m| m.has_focus(id));
    if focused && !was_focused {
        ui.data_mut(|d| d.insert_temp(pending, true));
    } else if focused
        && ui
            .data_mut(|d| d.remove_temp::<bool>(pending))
            .unwrap_or(false)
    {
        if let Some(mut state) = egui::text_edit::TextEditState::load(ui.ctx(), r.id) {
            state
                .cursor
                .set_char_range(Some(egui::text::CCursorRange::two(
                    egui::text::CCursor::new(0),
                    egui::text::CCursor::new(text_len),
                )));
            state.store(ui.ctx(), r.id);
        }
    } else if !focused {
        ui.data_mut(|d| d.remove::<bool>(pending));
    }
}

/// An XYZ vector editor (without a label).
pub fn vec3_fields(ui: &mut Ui, v: &mut Vec3, speed: f64) -> bool {
    // Compact number fields so three of them fit beside the label even in
    // a narrow (laptop) inspector.
    ui.spacing_mut().button_padding.x = 3.0;
    ui.spacing_mut().item_spacing.x = 4.0;
    ui.spacing_mut().interact_size.x = 24.0;
    ui.style_mut()
        .text_styles
        .insert(egui::TextStyle::Button, egui::FontId::proportional(12.5));
    // Each axis is a 14 pt badge overlapping its field by 4 pt; five item
    // gaps separate the six widgets.
    let gap = ui.spacing().item_spacing.x;
    // Never wider than the room left, so the Z field cannot run past the
    // panel's right edge.
    let w = ((ui.available_width() - 3.0 * 10.0 - 5.0 * gap - 2.0) / 3.0).clamp(16.0, 120.0);
    let mut c = false;
    c |= axis_field(ui, ("X", 0), PALETTE.axis_x, &mut v.x, speed, w);
    c |= axis_field(ui, ("Y", 1), PALETTE.axis_y, &mut v.y, speed, w);
    c |= axis_field(ui, ("Z", 2), PALETTE.axis_z, &mut v.z, speed, w);
    c
}

/// Plain number fields sharing the room left in a row equally (two to four
/// values without axis badges: a vec2, a rect, a border), compact like
/// [`vec3_fields`], so a row never runs past the panel's right edge.
pub fn floats_fields(ui: &mut Ui, values: &mut [f32], speed: f64) -> bool {
    if values.is_empty() {
        return false;
    }
    ui.spacing_mut().button_padding.x = 3.0;
    ui.spacing_mut().item_spacing.x = 4.0;
    ui.style_mut()
        .text_styles
        .insert(egui::TextStyle::Button, egui::FontId::proportional(12.5));
    let n = values.len() as f32;
    let gap = ui.spacing().item_spacing.x;
    let w = ((ui.available_width() - (n - 1.0) * gap - 2.0) / n).clamp(16.0, 120.0);
    // A field is at least this wide; its text is cut to fit it.
    ui.spacing_mut().interact_size.x = w;
    let d = decimals(speed);
    let mut changed = false;
    for v in values.iter_mut() {
        let before = *v;
        let shown = fit_decimals(ui, *v, d, w);
        let mixed = super::mixed::next_field(ui);
        let r = add_number(
            ui,
            DragValue::new(v)
                .speed(speed)
                .clamp_existing_to_range(false)
                .custom_formatter(move |x, _| fixed(x, shown))
                .update_while_editing(false)
                .custom_parser(parse_finite),
            (mixed != 0).then_some(mixed),
        );
        if !v.is_finite() {
            *v = before;
        } else if r.changed() {
            changed = true;
        }
    }
    changed
}

/// Scale fields with a link toggle in front: while linked (or while Ctrl
/// is held during a drag or as a typed value is committed) changing one
/// axis scales all three in proportion ([`uniform_scale`]), like the
/// scale lock of Unity and Unreal: the axis you edit drives, the other two
/// keep their ratio to it. While linked, a bracket under the three fields
/// shows they move together, and each linked edit is recorded for
/// [`take_linked_scale_edit`] so the caller can say which axis drove.
/// Returns whether the scale changed.
pub fn scale_fields(ui: &mut Ui, s: &mut Vec3, linked: &mut bool) -> bool {
    let before = *s;
    let icon = if *linked {
        super::icons::LINK
    } else {
        super::icons::LINK_BREAK
    };
    let tip = if *linked {
        "Scale linked (on): the axis you type in or drag drives, and the other two scale by the same factor, keeping the proportions. Click to unlink and edit one axis at a time."
    } else {
        "Scale unlinked: each axis changes on its own. Click to link them, so editing one axis scales all three by the same factor (or hold Ctrl while dragging or typing)."
    };
    // Clickable but not focusable: Tab goes from Rotation Z straight to
    // Scale X, as the fields read.
    let (rect, r) = ui.allocate_exact_size(egui::vec2(16.0, 16.0), Sense::CLICK);
    let color = if r.hovered() {
        PALETTE.text
    } else if *linked {
        PALETTE.accent
    } else {
        PALETTE.text_faint
    };
    ui.painter().text(
        rect.center(),
        egui::Align2::CENTER_CENTER,
        icon,
        egui::FontId::proportional(13.0),
        color,
    );
    let r = r
        .on_hover_cursor(egui::CursorIcon::PointingHand)
        .on_hover_text(tip);
    if r.clicked() {
        *linked = !*linked;
    }
    let fields_left = ui.cursor().min.x;
    let changed = vec3_fields(ui, s, 0.01);
    if *linked {
        // A bracket joining the three fields: they move together.
        let row = ui.min_rect();
        let y = row.max.y + 1.5;
        let (l, rgt) = (fields_left + 2.0, row.max.x - 2.0);
        let stroke = Stroke::new(1.0, PALETTE.accent.gamma_multiply(0.7));
        ui.painter()
            .line_segment([egui::pos2(l, y), egui::pos2(rgt, y)], stroke);
        for x in [l, rgt] {
            ui.painter()
                .line_segment([egui::pos2(x, y - 3.0), egui::pos2(x, y)], stroke);
        }
        ui.painter().line_segment(
            [
                egui::pos2(rect.center().x, rect.max.y),
                egui::pos2(rect.center().x, y),
            ],
            stroke,
        );
        ui.painter()
            .line_segment([egui::pos2(rect.center().x, y), egui::pos2(l, y)], stroke);
    }
    let ctrl = ui.input(|i| i.modifiers.command);
    if changed && (*linked || ctrl) {
        // The axis edited, read before the others follow it.
        let driver = driving_axis(before, *s);
        *s = uniform_scale(before, *s);
        if let Some(axis) = driver {
            let ratio = if before[axis].abs() < 1e-6 {
                None
            } else {
                Some(s[axis] / before[axis])
            };
            ui.data_mut(|d| {
                d.insert_temp(linked_scale_id(), LinkedScaleEdit { axis, ratio });
            });
        }
    }
    if !s.is_finite() {
        *s = before;
        return false;
    }
    changed && *s != before
}

/// A linked scale edit ([`scale_fields`]): which axis drove it and by what
/// factor the others followed (`None` when the driving axis was 0, so all
/// three took its new value).
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct LinkedScaleEdit {
    /// The axis typed in or dragged (0 = X, 1 = Y, 2 = Z).
    pub axis: usize,
    /// The factor every axis was multiplied by.
    pub ratio: Option<f32>,
}

impl LinkedScaleEdit {
    /// What the status bar says after the edit: which axis drove, which followed.
    #[must_use]
    pub fn message(&self) -> String {
        let names = ["X", "Y", "Z"];
        let driver = names[self.axis.min(2)];
        let others: Vec<&str> = (0..3)
            .filter(|&i| i != self.axis)
            .map(|i| names[i])
            .collect();
        let how = match self.ratio {
            Some(r) => format!("scaled ×{} with it", trim_ratio(r)),
            None => "took the same value (it was 0)".to_string(),
        };
        format!(
            "Scale linked: {driver} drove, {} and {} {how}. Click the link icon before Scale to edit one axis.",
            others[0], others[1]
        )
    }
}

/// A factor for messages: up to three decimals, no trailing zeros.
fn trim_ratio(r: f32) -> String {
    let s = format!("{r:.3}");
    s.trim_end_matches('0').trim_end_matches('.').to_string()
}

fn linked_scale_id() -> egui::Id {
    egui::Id::unique("widgets_linked_scale_edit")
}

/// The linked scale edit [`scale_fields`] made this frame, if any (taken: a
/// second call returns `None`).
pub fn take_linked_scale_edit(ctx: &egui::Context) -> Option<LinkedScaleEdit> {
    ctx.data_mut(|d| d.remove_temp::<LinkedScaleEdit>(linked_scale_id()))
}

/// The axis that changed most from `before` to `after`: the one a uniform
/// scale edit follows. `None` when nothing changed.
pub fn driving_axis(before: Vec3, after: Vec3) -> Option<usize> {
    let delta = (after - before).abs();
    let axis = if delta.x >= delta.y && delta.x >= delta.z {
        0
    } else if delta.y >= delta.z {
        1
    } else {
        2
    };
    (delta[axis] > 0.0).then_some(axis)
}

/// The uniform version of a scale edit from `before` to `after`: the axis
/// that changed most sets the ratio all three follow. An axis that was 0
/// cannot give a ratio: then every axis takes its new value.
pub fn uniform_scale(before: Vec3, after: Vec3) -> Vec3 {
    let Some(axis) = driving_axis(before, after) else {
        return after;
    };
    if before[axis].abs() < 1e-6 {
        return Vec3::splat(after[axis]);
    }
    let ratio = after[axis] / before[axis];
    let out = before * ratio;
    if out.is_finite() { out } else { after }
}

/// A labelled XYZ vector row.
pub fn vec3_row(ui: &mut Ui, label: &str, v: &mut Vec3, speed: f64) -> bool {
    let before = *v;
    let changed = row(ui, label, |ui| vec3_fields(ui, v, speed));
    // Never let a drag produce a non-finite value.
    if !v.is_finite() {
        *v = before;
        return false;
    }
    changed
}

pub use super::color_field::{ColorSpace, hex_in, parse_hex, parse_hex_in};

/// A linear-RGB colour row.
pub fn color3_row(ui: &mut Ui, label: &str, c: &mut Vec3) -> bool {
    color3_row_in(ui, label, c, ColorSpace::Linear)
}

/// An RGB colour row in the given colour space (the shared colour field of
/// [`super::color_field`]: swatch, picker and a hex field that commits).
pub fn color3_row_in(ui: &mut Ui, label: &str, c: &mut Vec3, space: ColorSpace) -> bool {
    row(ui, label, |ui| {
        super::color_field::color3(ui, label, c, space)
    })
}

/// A linear-RGBA colour row.
pub fn color4_row(ui: &mut Ui, label: &str, c: &mut Vec4) -> bool {
    color4_row_in(ui, label, c, ColorSpace::Linear)
}

/// An RGBA colour row (straight alpha) in the given colour space.
pub fn color4_row_in(ui: &mut Ui, label: &str, c: &mut Vec4, space: ColorSpace) -> bool {
    row(ui, label, |ui| {
        super::color_field::color4(ui, label, c, space)
    })
}

/// A combo box row choosing among `options` by index.
pub fn combo_row(
    ui: &mut Ui,
    label: &str,
    id: impl std::hash::Hash + std::fmt::Debug,
    selected: &mut usize,
    options: &[&str],
) -> bool {
    row(ui, label, |ui| combo(ui, id, selected, options))
}

/// A combo box choosing among `options` by index.
pub fn combo(
    ui: &mut Ui,
    id: impl std::hash::Hash + std::fmt::Debug,
    selected: &mut usize,
    options: &[&str],
) -> bool {
    let mut changed = false;
    let mixed = super::mixed::current(ui) == super::mixed::ALL;
    let current = if mixed {
        super::mixed::DASH
    } else {
        options.get(*selected).copied().unwrap_or("—")
    };
    egui::ComboBox::from_id_salt(id)
        .selected_text(current)
        .truncate()
        .width((ui.available_width() - 30.0).clamp(60.0, 240.0))
        .show_ui(ui, |ui| {
            for (i, o) in options.iter().enumerate() {
                if ui.selectable_label(!mixed && *selected == i, *o).clicked()
                    && (mixed || *selected != i)
                {
                    *selected = i;
                    changed = true;
                }
            }
        });
    if mixed && changed {
        super::mixed::touch(ui, super::mixed::ALL, false);
    }
    changed
}

/// A frameless icon button with a tooltip.
pub fn icon_button(ui: &mut Ui, icon: &str, tip: &str) -> Response {
    ui.add(
        egui::Button::new(RichText::new(icon).size(15.0))
            .frame(false)
            .min_size(egui::vec2(24.0, 24.0)),
    )
    .on_hover_text(tip)
}

/// How long the pointer rests on a list row before its tooltip shows
/// (longer than a button's: a row's tooltip is extra information, and a
/// list is crossed on the way to something else).
pub const ROW_TOOLTIP_DELAY: f32 = 0.7;

/// A list row's tooltip, the way desktop lists show them: beside the row
/// (right of it, top-aligned, so it never covers the rows above or below)
/// after the pointer has rested for [`ROW_TOOLTIP_DELAY`], and gone as soon
/// as the pointer moves. `inside` is the part of the row the pointer must
/// be on: icon buttons on the row show their own tooltips instead.
pub fn row_tooltip(resp: &Response, inside: egui::Rect, text: &str) {
    let ctx = &resp.ctx;
    let (pos, still_for) =
        ctx.input(|i| (i.pointer.hover_pos(), i.pointer.time_since_last_movement()));
    let on_row = pos.is_some_and(|p| inside.contains(p));
    let resting = still_for >= ROW_TOOLTIP_DELAY;
    if on_row && !resting && resp.hovered() {
        ctx.request_repaint_after_secs(ROW_TOOLTIP_DELAY - still_for);
    }
    let open = on_row && resting && egui::Tooltip::should_show_tooltip(resp, false);
    let mut tip = egui::Tooltip::for_widget(resp);
    tip.popup = tip
        .popup
        .open(open)
        .align(egui::RectAlign::RIGHT_START)
        .align_alternatives(&[egui::RectAlign::BOTTOM_START, egui::RectAlign::TOP_START]);
    tip.show(|u| {
        u.label(text);
    });
}

/// A toggle button showing an icon, highlighted when on.
pub fn icon_toggle(ui: &mut Ui, on: bool, icon: &str, tip: &str) -> Response {
    let text = RichText::new(icon)
        .size(15.0)
        .color(if on { PALETTE.accent } else { PALETTE.text });
    let b = egui::Button::new(text)
        .selected(on)
        .min_size(egui::vec2(26.0, 24.0))
        .frame_when_inactive(on);
    ui.add(b).on_hover_text(tip)
}

/// [`icon_toggle`] with a short word after the icon, for a toolbar toggle
/// whose icon alone does not say what it shows (the scene view's "UI").
pub fn icon_text_toggle(ui: &mut Ui, on: bool, icon: &str, text: &str, tip: &str) -> Response {
    let text = RichText::new(format!("{icon} {text}"))
        .size(13.0)
        .color(if on { PALETTE.accent } else { PALETTE.text });
    let b = egui::Button::new(text)
        .selected(on)
        .min_size(egui::vec2(26.0, 24.0))
        .frame_when_inactive(on);
    ui.add(b).on_hover_text(tip)
}

/// A button with an icon and text.
pub fn icon_text_button(ui: &mut Ui, icon: &str, text: &str) -> Response {
    ui.add(egui::Button::new(format!("{icon}  {text}")).min_size(egui::vec2(0.0, 24.0)))
}

/// A primary (accent-filled) button.
pub fn primary_button(ui: &mut Ui, text: impl Into<WidgetText>) -> Response {
    let b = egui::Button::new(text.into().color(Color32::WHITE))
        .fill(PALETTE.accent.gamma_multiply(0.85))
        .min_size(egui::vec2(80.0, 26.0));
    ui.add(b)
}

/// A panel title bar: icon + title on the left, room for buttons on the right.
pub fn panel_header<R>(
    ui: &mut Ui,
    icon: &str,
    title: &str,
    right: impl FnOnce(&mut Ui) -> R,
) -> R {
    ui.horizontal(|ui| {
        ui.set_min_height(26.0);
        ui.label(RichText::new(icon).color(PALETTE.text_dim));
        ui.label(RichText::new(title).text_style(theme::heading_style()));
        ui.with_layout(Layout::right_to_left(Align::Center), right)
            .inner
    })
    .inner
}

/// Keyboard choice in a filtered picker list of `len` entries: Up/Down
/// move the highlight (kept in egui memory under `id`, reset to the first
/// entry when the query changes), Enter picks it. Returns the highlighted
/// index (`None` for an empty list) and whether Enter was pressed; the
/// caller draws the highlight and picks the entry on Enter, so a single
/// match is picked by typing its name and pressing Enter.
pub fn picker_keys(ui: &Ui, id: egui::Id, query: &str, len: usize) -> (Option<usize>, bool) {
    let key_id = id.with("picker_query");
    let sel_id = id.with("picker_sel");
    let (last_query, mut sel) = ui.data(|d| {
        (
            d.get_temp::<String>(key_id).unwrap_or_default(),
            d.get_temp::<usize>(sel_id).unwrap_or(0),
        )
    });
    if last_query != query {
        sel = 0;
    }
    let (down, up, enter) = ui.input_mut(|i| {
        (
            i.consume_key(egui::Modifiers::NONE, egui::Key::ArrowDown),
            i.consume_key(egui::Modifiers::NONE, egui::Key::ArrowUp),
            // Enter belongs to the open picker: it must not also press the
            // default button of the dialog the picker is in.
            i.consume_key(egui::Modifiers::NONE, egui::Key::Enter),
        )
    });
    if len == 0 {
        sel = 0;
    } else {
        if down {
            sel = (sel + 1).min(len - 1);
        }
        if up {
            sel = sel.saturating_sub(1);
        }
        sel = sel.min(len - 1);
    }
    ui.data_mut(|d| {
        d.insert_temp(key_id, query.to_string());
        d.insert_temp(sel_id, sel);
    });
    ((len > 0).then_some(sel), enter)
}

/// A search box with a magnifier icon and a clear button. Returns true when
/// the text changed.
pub fn search_field(ui: &mut Ui, text: &mut String, hint: &str) -> Response {
    let frame = egui::Frame::new()
        .fill(PALETTE.bg_deep)
        .stroke(Stroke::new(1.0, PALETTE.border))
        .corner_radius(CornerRadius::same(4))
        .inner_margin(egui::Margin::symmetric(6, 1));
    frame
        .show(ui, |ui| {
            ui.horizontal(|ui| {
                ui.label(RichText::new(super::icons::MAGNIFYING_GLASS).color(PALETTE.text_faint));
                let w = ui.available_width() - if text.is_empty() { 0.0 } else { 22.0 };
                let r = ui.add(
                    egui::TextEdit::singleline(text)
                        .hint_text(hint)
                        .frame(egui::Frame::NONE)
                        .desired_width(w.max(20.0)),
                );
                if !text.is_empty()
                    && ui
                        .add(
                            egui::Button::new(RichText::new(super::icons::X).size(11.0))
                                .frame(false),
                        )
                        .on_hover_text("Clear")
                        .clicked()
                {
                    text.clear();
                }
                r
            })
            .inner
        })
        .inner
}

/// A collapsible component card with an icon, title and a right-aligned
/// overflow menu. Returns the body's return value (if open) and whether the
/// header asked for removal.
#[derive(Clone, Copy, Debug)]
pub struct CardResponse {
    /// "Remove component" was chosen.
    pub remove: bool,
    /// "Reset to defaults" was chosen.
    pub reset: bool,
    /// "Copy values" was chosen.
    pub copy: bool,
    /// "Paste values" was chosen.
    pub paste: bool,
    /// Body changed something.
    pub changed: bool,
}

/// Draws a component card, open while `open` (a click on the title
/// toggles it). `header` adds to the right end of the header row (laid out
/// right to left, left of the options menu): status that must not move the
/// body, such as a prefab instance's override badge. `body` returns
/// whether it changed anything.
///
/// The card draws in its own id scope (`id`), so the widgets of different
/// cards never share an id: two sections may both have a "Layers" header
/// with the same salt (a material's and a collider's) without egui's
/// "First use of widget ID" warning or one header opening the other.
#[allow(clippy::too_many_arguments)]
pub fn component_card(
    ui: &mut Ui,
    id: impl std::hash::Hash + std::fmt::Debug,
    icon: &str,
    title: &str,
    removable: bool,
    can_paste: bool,
    open: &mut bool,
    header: impl FnOnce(&mut Ui),
    body: impl FnOnce(&mut Ui) -> bool,
) -> CardResponse {
    ui.push_id(&id, |ui| {
        card_in_scope(
            ui, &id, icon, title, removable, can_paste, open, header, body,
        )
    })
    .inner
}

#[allow(clippy::too_many_arguments)]
fn card_in_scope(
    ui: &mut Ui,
    id: impl std::hash::Hash + std::fmt::Debug,
    icon: &str,
    title: &str,
    removable: bool,
    can_paste: bool,
    open: &mut bool,
    header: impl FnOnce(&mut Ui),
    body: impl FnOnce(&mut Ui) -> bool,
) -> CardResponse {
    let mut out = CardResponse {
        remove: false,
        reset: false,
        copy: false,
        paste: false,
        changed: false,
    };
    let id = ui.make_persistent_id(id);
    let mut state =
        egui::collapsing_header::CollapsingState::load_with_default_open(ui.ctx(), id, *open);
    if state.is_open() != *open {
        state.set_open(*open);
    }
    let header_frame = egui::Frame::new()
        .fill(PALETTE.bg_raised)
        .corner_radius(CornerRadius::same(4))
        .inner_margin(egui::Margin::symmetric(4, 2));
    header_frame.show(ui, |ui| {
        ui.horizontal(|ui| {
            ui.set_min_height(24.0);
            let caret = if state.is_open() {
                super::icons::CARET_DOWN
            } else {
                super::icons::CARET_RIGHT
            };
            let title_resp = ui.add(
                egui::Button::new(
                    RichText::new(format!("{caret}  {icon}  {title}"))
                        .text_style(theme::heading_style()),
                )
                .frame(false),
            );
            if title_resp.clicked() {
                state.toggle(ui);
                *open = state.is_open();
            }
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                ui.menu_button(
                    RichText::new(super::icons::DOTS_THREE_VERTICAL).size(15.0),
                    |m| {
                        if m.button(format!("{}  Copy values", super::icons::COPY))
                            .clicked()
                        {
                            out.copy = true;
                            m.close();
                        }
                        if m.add_enabled(
                            can_paste,
                            egui::Button::new(format!("{}  Paste values", super::icons::CLIPBOARD)),
                        )
                        .clicked()
                        {
                            out.paste = true;
                            m.close();
                        }
                        if m.button(format!(
                            "{}  Reset to defaults",
                            super::icons::ARROW_COUNTER_CLOCKWISE
                        ))
                        .clicked()
                        {
                            out.reset = true;
                            m.close();
                        }
                        if removable {
                            m.separator();
                            if m.button(
                                RichText::new(format!("{}  Remove component", super::icons::TRASH))
                                    .color(PALETTE.error),
                            )
                            .clicked()
                            {
                                out.remove = true;
                                m.close();
                            }
                        }
                    },
                )
                .response
                .on_hover_text("Component options");
                header(ui);
            });
        });
    });
    // The collapsing body can be handed a rect wider than the card (it
    // follows the header row); keep it within the panel.
    let width = ui.available_width();
    state.show_body_unindented(ui, |ui| {
        ui.set_max_width(width);
        egui::Frame::new()
            .inner_margin(egui::Margin {
                left: 8,
                right: 4,
                top: 4,
                bottom: 8,
            })
            .show(ui, |ui| {
                out.changed = body(ui);
            });
    });
    out
}

/// Draws a small rounded "chip" label.
pub fn chip(ui: &mut Ui, text: &str, color: Color32) -> Response {
    let galley = ui.painter().layout_no_wrap(
        text.to_string(),
        egui::FontId::proportional(11.5),
        Color32::WHITE,
    );
    let size = galley.size() + egui::vec2(12.0, 4.0);
    let (rect, resp) = ui.allocate_exact_size(size, Sense::click());
    ui.painter()
        .rect_filled(rect, CornerRadius::same(9), color.gamma_multiply(0.35));
    ui.painter()
        .galley(rect.min + egui::vec2(6.0, 2.0), galley, Color32::WHITE);
    resp
}

/// Faint helper text, wrapped.
pub fn hint(ui: &mut Ui, text: &str) {
    ui.add(egui::Label::new(RichText::new(text).color(PALETTE.text_faint)).wrap());
}

/// A centred empty-state message with an icon.
pub fn empty_state(ui: &mut Ui, icon: &str, title: &str, body: &str) {
    ui.vertical_centered(|ui| {
        ui.add_space((ui.available_height() * 0.25).clamp(8.0, 80.0));
        ui.label(RichText::new(icon).size(28.0).color(PALETTE.text_faint));
        ui.add_space(4.0);
        ui.label(RichText::new(title).color(PALETTE.text_dim));
        ui.add(egui::Label::new(RichText::new(body).color(PALETTE.text_faint).size(12.0)).wrap());
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn long_paths_lose_their_middle() {
        assert_eq!(elide_middle("/short/path", 40), "/short/path");
        let long = "/tmp/claude-1000/-home-someone-projects/845ad66e-5c17-4936/scratchpad/ux/Projects/sky_obby-build/windows";
        let e = elide_middle(long, PATH_CHARS);
        assert_eq!(e.chars().count(), PATH_CHARS);
        assert!(
            e.starts_with("/tmp/clau") && e.ends_with("sky_obby-build/windows"),
            "{e}"
        );
        assert!(e.contains('…'));
        // Multi-byte characters are cut on character boundaries.
        assert_eq!(elide_middle("ééééééééééé", 6).chars().count(), 6);
    }

    #[test]
    fn uniform_scale_follows_the_changed_axis() {
        let b = Vec3::new(1.0, 2.0, 4.0);
        assert_eq!(
            uniform_scale(b, Vec3::new(2.0, 2.0, 4.0)),
            Vec3::new(2.0, 4.0, 8.0)
        );
        assert_eq!(
            uniform_scale(b, Vec3::new(1.0, 1.0, 4.0)),
            Vec3::new(0.5, 1.0, 2.0)
        );
        assert_eq!(uniform_scale(b, b), b, "no change");
        assert_eq!(driving_axis(b, b), None);
        assert_eq!(driving_axis(b, Vec3::new(1.0, 1.0, 4.0)), Some(1));
        let msg = LinkedScaleEdit {
            axis: 1,
            ratio: Some(2.5),
        }
        .message();
        assert!(
            msg.starts_with("Scale linked: Y drove, X and Z scaled ×2.5"),
            "{msg}"
        );
        let zero = LinkedScaleEdit {
            axis: 0,
            ratio: None,
        }
        .message();
        assert!(
            zero.contains("X drove, Y and Z took the same value"),
            "{zero}"
        );
        // From a zero axis every axis takes the new value.
        let z = Vec3::new(0.0, 2.0, 2.0);
        assert_eq!(uniform_scale(z, Vec3::new(0.5, 2.0, 2.0)), Vec3::splat(0.5));
        // Negative (mirrored) scales keep their signs.
        let m = Vec3::new(-1.0, 1.0, 1.0);
        assert_eq!(
            uniform_scale(m, Vec3::new(-2.0, 1.0, 1.0)),
            Vec3::new(-2.0, 2.0, 2.0)
        );
    }

    #[test]
    fn typed_numbers_must_be_finite() {
        assert_eq!(parse_finite(" 2.5 "), Some(2.5));
        assert_eq!(parse_finite("1 000"), Some(1000.0));
        assert_eq!(parse_finite("\u{2212}3"), Some(-3.0));
        assert_eq!(parse_finite("1e3"), Some(1000.0));
        for garbage in ["NaN", "nan", "inf", "-inf", "infinity", "1e999", "", "abc"] {
            assert_eq!(parse_finite(garbage), None, "{garbage}");
        }
    }

    fn hex_of(c: Vec3) -> String {
        hex_in(c, ColorSpace::Linear)
    }

    #[test]
    fn labels_fit_at_small_widths_and_long_names_end_in_an_ellipsis() {
        // A 1366×768 inspector is about 318 points wide.
        let lw = label_width(318.0);
        assert!(lw >= 130.0, "{lw}");
        assert!(318.0 - lw >= VALUE_MIN_WIDTH, "values keep their room");
        assert_eq!(label_width(2000.0), LABEL_WIDTH);
        assert_eq!(label_width(10.0), 72.0);
        assert_eq!(label_width(f32::NAN), LABEL_WIDTH);
        let ctx = egui::Context::default();
        theme::install(&ctx);
        let mut checked = false;
        let mut out = ctx.run_ui(egui::RawInput::default(), |root| {
            egui::CentralPanel::default().show(root, |u| {
                let font = egui::FontId::proportional(theme::BODY_SIZE - 0.5);
                // The inspector's longest common labels fit the column.
                for label in ["Linear damping", "Chromatic aberration", "Field of view"] {
                    let w = u
                        .painter()
                        .layout_no_wrap(label.to_string(), font.clone(), Color32::WHITE)
                        .size()
                        .x;
                    assert!(w <= lw - 6.0, "{label}: {w} > {}", lw - 6.0);
                }
                let g = clipped_galley(
                    u.painter(),
                    "a_really_long_texture_name_that_never_fits.png",
                    egui::FontId::proportional(12.5),
                    Color32::WHITE,
                    80.0,
                    1,
                );
                assert_eq!(g.rows.len(), 1);
                assert!(g.text().ends_with('…') || g.rows[0].text().ends_with('…'));
                assert!(g.size().x <= 80.5);
                checked = true;
            });
        });
        out.textures_delta.clear();
        assert!(checked);
    }

    #[test]
    fn vector_fields_stay_inside_a_narrow_panel() {
        let ctx = egui::Context::default();
        theme::install(&ctx);
        for width in [200.0f32, 240.0, 318.0] {
            let mut right = 0.0f32;
            let mut panel_right = 0.0f32;
            let mut out = ctx.run_ui(egui::RawInput::default(), |root| {
                egui::CentralPanel::default().show(root, |u| {
                    u.set_max_width(width);
                    panel_right = u.max_rect().max.x;
                    let mut v = Vec3::new(-123.456, 7.5, -1000.25);
                    vec3_row(u, "Collider size", &mut v, 0.01);
                    right = u.min_rect().max.x;
                });
            });
            out.textures_delta.clear();
            assert!(
                right <= panel_right + 0.5,
                "{width}: {right} > {panel_right}"
            );
        }
        let mut out = ctx.run_ui(egui::RawInput::default(), |root| {
            egui::CentralPanel::default().show(root, |u| {
                assert_eq!(fit_decimals(u, 1.5, 3, 200.0), 3);
                assert!(fit_decimals(u, -1000.125, 3, 34.0) < 3);
            });
        });
        out.textures_delta.clear();
    }

    #[test]
    fn a_narrow_field_shows_fewer_decimals_but_keeps_the_value() {
        let ctx = egui::Context::default();
        theme::install(&ctx);
        let mut v = 98765.43f32;
        let frame = |events: Vec<egui::Event>, v: &mut f32| {
            let mut field = egui::Rect::NOTHING;
            let input = egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    egui::vec2(400.0, 200.0),
                )),
                events,
                ..Default::default()
            };
            let mut out = ctx.run_ui(input, |root| {
                egui::CentralPanel::default().show(root, |u| {
                    field = u
                        .horizontal(|u| narrow_drag_value(u, v, 0.01, 40.0, None))
                        .response
                        .rect;
                });
            });
            out.textures_delta.clear();
            let mut texts = Vec::new();
            for s in &out.shapes {
                if let egui::Shape::Text(t) = &s.shape {
                    texts.push(t.galley.text().to_string());
                }
            }
            (texts, field)
        };
        let (shown, field) = frame(vec![], &mut v);
        assert!(
            shown
                .iter()
                .any(|t| t.starts_with("98765") && !t.contains(".430")),
            "fewer decimals shown: {shown:?}"
        );
        // Click into the field, then Tab away without typing.
        let at = egui::pos2(field.min.x + 20.0, field.center().y);
        let press = |pressed| egui::Event::PointerButton {
            pos: at,
            button: egui::PointerButton::Primary,
            pressed,
            modifiers: egui::Modifiers::NONE,
        };
        frame(vec![egui::Event::PointerMoved(at)], &mut v);
        frame(vec![press(true)], &mut v);
        frame(vec![press(false)], &mut v);
        let (editing, _) = frame(vec![], &mut v);
        assert!(
            editing.iter().any(|t| t.contains("98765.430")),
            "the full value is typed in: {editing:?}"
        );
        let tab = egui::Event::Key {
            key: egui::Key::Tab,
            physical_key: None,
            pressed: true,
            repeat: false,
            modifiers: egui::Modifiers::NONE,
        };
        frame(vec![tab], &mut v);
        frame(vec![], &mut v);
        assert!(
            (v - 98765.43).abs() < 1e-2,
            "the value kept its decimals: {v}"
        );
    }

    #[test]
    fn numbers_that_round_to_zero_have_no_sign() {
        assert_eq!(fixed(-0.0001, 2), "0.00");
        assert_eq!(fixed(-0.0, 3), "0.000");
        assert_eq!(fixed(-0.004, 2), "0.00");
        assert_eq!(fixed(-0.005_1, 2), "-0.01");
        assert_eq!(fixed(-3.0, 0), "-3");
        assert_eq!(fixed(-0.4, 0), "0");
        assert_eq!(fixed(1.25, 1), "1.2");
    }

    #[test]
    fn decimals_follow_speed() {
        assert_eq!(decimals(1.0), 1);
        assert_eq!(decimals(0.1), 2);
        assert_eq!(decimals(0.01), 3);
    }

    #[test]
    fn unmultiplied_round_trip_keeps_color_when_alpha_changes() {
        let c = Vec4::new(0.18, 0.18, 0.18, 1.0);
        let mut rgba = egui::Rgba::from_rgba_unmultiplied(c.x, c.y, c.z, 0.39);
        let [r, g, b, a] = rgba.to_rgba_unmultiplied();
        assert!((r - 0.18).abs() < 1e-5 && (g - 0.18).abs() < 1e-5 && (b - 0.18).abs() < 1e-5);
        assert!((a - 0.39).abs() < 1e-6);
        // The old code read premultiplied channels: 0.18 * 0.39.
        rgba = egui::Rgba::from_rgba_unmultiplied(0.18, 0.18, 0.18, 0.39);
        assert!(rgba.r() < 0.1);
    }

    #[test]
    fn hex_parsing_round_trips() {
        let c = parse_hex("#FF8000").unwrap();
        assert_eq!(hex_of(c), "#FF8000");
        assert_eq!(hex_of(parse_hex("fff").unwrap()), "#FFFFFF");
        assert!(parse_hex("#12").is_none());
        assert!(parse_hex("zzzzzz").is_none());
    }

    #[test]
    fn hex_formats_linear_colors() {
        assert_eq!(hex_of(Vec3::ONE), "#FFFFFF");
        assert_eq!(hex_of(Vec3::ZERO), "#000000");
    }

    #[test]
    fn hex_matches_the_color_picker() {
        // The picker converts with the exact sRGB curve; the hex field used
        // gamma 2.2, so #E6E6E6 showed as R 231 in the picker.
        for byte in 0..=255u8 {
            let linear = egui::ecolor::linear_f32_from_gamma_u8(byte);
            let picker = Color32::from(egui::Rgba::from_rgb(linear, linear, linear));
            let hex = hex_of(Vec3::splat(linear));
            assert_eq!(
                hex,
                format!("#{0:02X}{0:02X}{0:02X}", picker.r()),
                "byte {byte}"
            );
            assert_eq!(parse_hex(&hex).unwrap(), Vec3::splat(linear));
        }
        assert_eq!(hex_of(parse_hex("#E6E6E6").unwrap()), "#E6E6E6");
    }

    #[test]
    fn display_colors_keep_their_hex_values() {
        // Game UI colours are drawn as authored: #E07020 is stored as
        // 224/255, 112/255, 32/255, not linearized (which rendered redder).
        let c = parse_hex_in("#E07020", ColorSpace::Display).unwrap();
        assert!((c.x - 224.0 / 255.0).abs() < 1e-6);
        assert!((c.y - 112.0 / 255.0).abs() < 1e-6);
        assert!((c.z - 32.0 / 255.0).abs() < 1e-6);
        assert_eq!(hex_in(c, ColorSpace::Display), "#E07020");
        let linear = parse_hex_in("#E07020", ColorSpace::Linear).unwrap();
        assert!(linear.y < c.y * 0.5, "linear storage is much darker");
        assert_eq!(
            ColorSpace::of_field("ui_button.normal.color"),
            ColorSpace::Display
        );
        assert_eq!(ColorSpace::of_field("ui_image"), ColorSpace::Display);
        assert_eq!(ColorSpace::of_field("point_light"), ColorSpace::Linear);
        assert_eq!(ColorSpace::of_field("env"), ColorSpace::Linear);
    }
}
