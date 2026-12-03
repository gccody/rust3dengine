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

/// [`row`] with a hover explanation on the label.
pub fn row_with_tip<R>(
    ui: &mut Ui,
    label: &str,
    tip: Option<&str>,
    add: impl FnOnce(&mut Ui) -> R,
) -> R {
    let lw = label_width(ui.available_width());
    let r = ui.horizontal(|ui| {
        ui.set_min_height(ROW_HEIGHT);
        let (rect, resp) = ui.allocate_exact_size(egui::vec2(lw, ROW_HEIGHT), Sense::hover());
        let galley = ui.painter().layout(
            label.to_string(),
            egui::FontId::proportional(theme::BODY_SIZE - 0.5),
            PALETTE.text_dim,
            lw - 6.0,
        );
        let truncated = galley.rows.len() > 1;
        let text_pos = egui::pos2(rect.min.x, rect.center().y - galley.rows[0].height() / 2.0);
        if truncated {
            let one = ui.painter().layout_no_wrap(
                ellipsize(label, lw - 6.0, ui),
                egui::FontId::proportional(theme::BODY_SIZE - 0.5),
                PALETTE.text_dim,
            );
            ui.painter().galley(text_pos, one, PALETTE.text_dim);
        } else {
            ui.painter().galley(text_pos, galley, PALETTE.text_dim);
        }
        match (tip, truncated) {
            (Some(t), _) => {
                resp.on_hover_text(format!("{label}\n\n{t}"));
            }
            (None, true) => {
                resp.on_hover_text(label);
            }
            _ => {}
        }
        ui.with_layout(Layout::left_to_right(Align::Center), add)
            .inner
    });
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
    ui.add(
        DragValue::new(v)
            .speed(speed)
            .range(range)
            .clamp_existing_to_range(false)
            .fixed_decimals(d)
            .update_while_editing(false),
    )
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
        ui.add(slider(v, range).max_decimals(3)).changed()
    })
}

/// A checkbox row (label on the left like every other property).
pub fn bool_row(ui: &mut Ui, label: &str, v: &mut bool) -> bool {
    row(ui, label, |ui| ui.checkbox(v, "").changed())
}

/// A single-line text row.
pub fn text_row(ui: &mut Ui, label: &str, v: &mut String) -> bool {
    row(ui, label, |ui| {
        ui.add(egui::TextEdit::singleline(v).desired_width(f32::INFINITY))
            .changed()
    })
}

/// One axis component of a vector editor: a coloured axis letter followed
/// by a drag value. Dragging on the letter scrubs the value too, like in
/// Unity.
fn axis_field(
    ui: &mut Ui,
    axis: &str,
    color: Color32,
    v: &mut f32,
    speed: f64,
    width: f32,
) -> bool {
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
        }
    }
    let resp = resp.on_hover_cursor(egui::CursorIcon::ResizeHorizontal);
    let _ = resp;
    ui.add_space(-4.0);
    changed |= narrow_drag_value(ui, v, speed, width);
    changed
}

/// A number field `width` points wide. In a narrow panel it *shows* fewer
/// decimals so the number fits instead of running past the panel's edge,
/// but the value keeps its precision: while the field is typed in or
/// dragged it uses the full decimals (egui writes the field's text back
/// when it loses focus, and rounds drags to the decimals it uses).
fn narrow_drag_value(ui: &mut Ui, v: &mut f32, speed: f64, width: f32) -> bool {
    let full = decimals(speed);
    let layout = Layout::centered_and_justified(ui.layout().main_dir());
    ui.allocate_ui_with_layout(egui::vec2(width, ROW_HEIGHT - 2.0), layout, |u| {
        // The id the drag value will take, to see whether it is in use.
        let id = u.next_auto_id();
        let in_use = u.memory(|m| m.has_focus(id)) || u.ctx().is_being_dragged(id);
        let shown = if in_use {
            full
        } else {
            fit_decimals(u, *v, full, width)
        };
        u.add(
            DragValue::new(v)
                .speed(speed)
                .fixed_decimals(full)
                .custom_formatter(move |x, _| format!("{x:.shown$}"))
                .update_while_editing(false),
        )
    })
    .inner
    .changed()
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
    c |= axis_field(ui, "X", PALETTE.axis_x, &mut v.x, speed, w);
    c |= axis_field(ui, "Y", PALETTE.axis_y, &mut v.y, speed, w);
    c |= axis_field(ui, "Z", PALETTE.axis_z, &mut v.z, speed, w);
    c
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

/// How a colour field's numbers relate to what is shown on screen.
///
/// Scene lighting works in linear light (materials, lights, fog), so those
/// colours are stored linear and the hex field converts with the sRGB
/// transfer curve. Game-UI colours are display-space (sRGB) values that the
/// HUD draws exactly as authored, so their hex and picker show the stored
/// numbers unchanged. Editing a display colour as if it were linear made a
/// typed `#E07020` render darker and redder in the game.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ColorSpace {
    /// Linear-light values (materials, lights, environment).
    Linear,
    /// Display-space sRGB values (game UI).
    Display,
}

impl ColorSpace {
    /// The colour space of a reflected field: game-UI components
    /// (`ui_*` kinds) store display-space colours, everything else linear.
    pub fn of_field(path: &str) -> Self {
        if path.starts_with("ui_") {
            Self::Display
        } else {
            Self::Linear
        }
    }

    /// Stored value in 0..1 to an 8-bit sRGB channel.
    pub fn to_srgb_u8(self, v: f32) -> u8 {
        match self {
            Self::Linear => egui::ecolor::gamma_u8_from_linear_f32(v),
            Self::Display => (v.clamp(0.0, 1.0) * 255.0).round() as u8,
        }
    }

    /// An 8-bit sRGB channel to a stored value.
    pub fn from_srgb_u8(self, b: u8) -> f32 {
        match self {
            Self::Linear => egui::ecolor::linear_f32_from_gamma_u8(b),
            Self::Display => f32::from(b) / 255.0,
        }
    }
}

/// A linear-RGB colour row.
pub fn color3_row(ui: &mut Ui, label: &str, c: &mut Vec3) -> bool {
    color3_row_in(ui, label, c, ColorSpace::Linear)
}

/// An RGB colour row in the given colour space.
pub fn color3_row_in(ui: &mut Ui, label: &str, c: &mut Vec3, space: ColorSpace) -> bool {
    row(ui, label, |ui| {
        let mut changed = match space {
            ColorSpace::Linear => {
                let mut rgb = [c.x, c.y, c.z];
                let changed = egui::color_picker::color_edit_button_rgb(ui, &mut rgb).changed();
                if changed {
                    *c = Vec3::from_array(rgb);
                }
                changed
            }
            ColorSpace::Display => {
                let mut srgb = display_srgb(*c);
                let changed = egui::color_picker::color_edit_button_srgb(ui, &mut srgb).changed();
                if changed {
                    *c = Vec3::from_array(srgb.map(|b| f32::from(b) / 255.0));
                }
                changed
            }
        };
        changed |= hex_edit(ui, label, c, space);
        changed
    })
}

/// A linear-RGBA colour row.
pub fn color4_row(ui: &mut Ui, label: &str, c: &mut Vec4) -> bool {
    color4_row_in(ui, label, c, ColorSpace::Linear)
}

/// An RGBA colour row (straight alpha) in the given colour space.
pub fn color4_row_in(ui: &mut Ui, label: &str, c: &mut Vec4, space: ColorSpace) -> bool {
    row(ui, label, |ui| {
        let mut changed = match space {
            ColorSpace::Linear => linear_rgba_picker(ui, c),
            ColorSpace::Display => {
                let [r, g, b] = display_srgb(c.truncate());
                let a = (c.w.clamp(0.0, 1.0) * 255.0).round() as u8;
                let mut color = Color32::from_rgba_unmultiplied(r, g, b, a);
                let changed = egui::color_picker::color_edit_button_srgba(
                    ui,
                    &mut color,
                    egui::color_picker::Alpha::OnlyBlend,
                )
                .changed();
                if changed {
                    let [r, g, b, a] = color.to_srgba_unmultiplied();
                    // At alpha 0 the colour is unrecoverable from egui's
                    // premultiplied storage: keep the previous RGB.
                    *c = if a == 0 {
                        Vec4::new(c.x, c.y, c.z, 0.0)
                    } else {
                        Vec4::new(f32::from(r), f32::from(g), f32::from(b), f32::from(a)) / 255.0
                    };
                }
                changed
            }
        };
        let mut rgb = c.truncate();
        if hex_edit(ui, label, &mut rgb, space) {
            *c = rgb.extend(c.w);
            changed = true;
        }
        changed
    })
}

/// The linear RGBA picker of [`color4_row`]. Returns true when it changed.
fn linear_rgba_picker(ui: &mut Ui, c: &mut Vec4) -> bool {
    let mut rgba = egui::Rgba::from_rgba_unmultiplied(c.x, c.y, c.z, c.w);
    let changed = egui::color_picker::color_edit_button_rgba(
        ui,
        &mut rgba,
        egui::color_picker::Alpha::OnlyBlend,
    )
    .changed();
    if changed {
        // egui's `Rgba` is premultiplied; materials store straight
        // (unmultiplied) colour, so lowering alpha must not darken it.
        let [r, g, b, a] = rgba.to_rgba_unmultiplied();
        let next = Vec4::new(r, g, b, a);
        if next.is_finite() {
            // At alpha 0 the colour is unrecoverable from premultiplied
            // values: keep the previous RGB.
            *c = if a <= 1e-6 {
                Vec4::new(c.x, c.y, c.z, 0.0)
            } else {
                next
            };
        }
    }
    changed
}

/// A display-space colour as 8-bit sRGB channels.
fn display_srgb(c: Vec3) -> [u8; 3] {
    c.to_array().map(|v| ColorSpace::Display.to_srgb_u8(v))
}

/// An editable `#RRGGBB` (sRGB) field for a colour stored in `space`;
/// applies on Enter or when focus leaves.
fn hex_edit(ui: &mut Ui, salt: &str, c: &mut Vec3, space: ColorSpace) -> bool {
    let id = ui.make_persistent_id(("hex", salt));
    let mut text: String = ui
        .data_mut(|d| d.get_temp::<String>(id))
        .unwrap_or_else(|| hex_in(*c, space));
    let r = ui.add(
        egui::TextEdit::singleline(&mut text)
            .font(egui::TextStyle::Monospace)
            .desired_width(74.0)
            .text_color(PALETTE.text_dim),
    );
    let mut changed = false;
    if r.has_focus() {
        ui.data_mut(|d| d.insert_temp(id, text));
    } else {
        if r.lost_focus()
            && let Some(v) = parse_hex_in(&text, space)
            && v != *c
        {
            *c = v;
            changed = true;
        }
        ui.data_mut(|d| d.remove::<String>(id));
    }
    r.on_hover_text("Hex colour (sRGB, as on screen). Type a value and press Enter.");
    changed
}

/// Parses `#RRGGBB` / `RRGGBB` / `#RGB` (sRGB) into a linear colour.
pub fn parse_hex(s: &str) -> Option<Vec3> {
    parse_hex_in(s, ColorSpace::Linear)
}

/// Parses `#RRGGBB` / `RRGGBB` / `#RGB` (sRGB) into a colour stored in `space`.
pub fn parse_hex_in(s: &str, space: ColorSpace) -> Option<Vec3> {
    let h = s.trim().trim_start_matches('#');
    let expand: String = match h.len() {
        3 => h.chars().flat_map(|c| [c, c]).collect(),
        6 => h.to_string(),
        _ => return None,
    };
    let v = u32::from_str_radix(&expand, 16).ok()?;
    let channel = |shift: u32| space.from_srgb_u8(((v >> shift) & 0xff) as u8);
    Some(Vec3::new(channel(16), channel(8), channel(0)))
}

/// The `#RRGGBB` text of a colour stored in `space`; the same numbers the
/// colour picker shows.
pub fn hex_in(c: Vec3, space: ColorSpace) -> String {
    let [r, g, b] = c.to_array().map(|v| space.to_srgb_u8(v));
    format!("#{r:02X}{g:02X}{b:02X}")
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
    let current = options.get(*selected).copied().unwrap_or("—");
    egui::ComboBox::from_id_salt(id)
        .selected_text(current)
        .width((ui.available_width() - 30.0).clamp(60.0, 240.0))
        .show_ui(ui, |ui| {
            for (i, o) in options.iter().enumerate() {
                if ui.selectable_label(*selected == i, *o).clicked() && *selected != i {
                    *selected = i;
                    changed = true;
                }
            }
        });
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

/// Draws a component card. `body` returns whether it changed anything.
pub fn component_card(
    ui: &mut Ui,
    id: impl std::hash::Hash + std::fmt::Debug,
    icon: &str,
    title: &str,
    removable: bool,
    can_paste: bool,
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
        egui::collapsing_header::CollapsingState::load_with_default_open(ui.ctx(), id, true);
    let header_frame = egui::Frame::new()
        .fill(PALETTE.bg_raised)
        .corner_radius(CornerRadius::same(4))
        .inner_margin(egui::Margin::symmetric(4, 2));
    header_frame.show(ui, |ui| {
        ui.horizontal(|ui| {
            ui.set_min_height(24.0);
            let open = state.is_open();
            let caret = if open {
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
                        .horizontal(|u| narrow_drag_value(u, v, 0.01, 40.0))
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
