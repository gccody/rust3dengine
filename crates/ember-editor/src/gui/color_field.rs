//! The one colour field every panel uses: a swatch that opens the picker and
//! an editable `#RRGGBB` hex field that commits what the user types.
//!
//! Materials, lights, fog, particles and game-UI colours used to share the
//! picker but not the commit rules, and a typed hex value was lost on the
//! particle colour while the same field on materials worked. Every colour in
//! the editor now goes through [`color3`] / [`color4`] (the inspector rows in
//! [`super::widgets`] and the designed rows in [`super::prop_rows`] call
//! them), so the rules are written once:
//!
//! * a complete `#RRGGBB` commits as soon as it is typed (the swatch and the
//!   scene update live, like Unreal's hex field);
//! * Enter, Tab or clicking elsewhere commits any valid value, including the
//!   short `#RGB` form; an invalid value (or Escape) is discarded and the
//!   field shows the stored colour again;
//! * the text edit has an explicit id derived from the field's own id, so
//!   rows appearing or disappearing above it never hand the typed text to a
//!   different field;
//! * alpha and HDR intensity above 1 are kept when only the hue is typed.

use egui::{Color32, Ui};
use ember_runtime::core::glam::{Vec3, Vec4};

use super::theme::PALETTE;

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

/// Parses `#RRGGBB` / `RRGGBB` / `#RGB` (sRGB) into a linear colour.
pub fn parse_hex(s: &str) -> Option<Vec3> {
    parse_hex_in(s, ColorSpace::Linear)
}

/// Parses `#RRGGBB` / `RRGGBB` / `#RGB` (sRGB) into a colour stored in `space`.
pub fn parse_hex_in(s: &str, space: ColorSpace) -> Option<Vec3> {
    let h = s.trim().trim_start_matches('#');
    if !h.chars().all(|c| c.is_ascii_hexdigit()) {
        return None;
    }
    let expand: String = match h.len() {
        3 => h.chars().flat_map(|c| [c, c]).collect(),
        6 => h.to_string(),
        _ => return None,
    };
    let v = u32::from_str_radix(&expand, 16).ok()?;
    let channel = |shift: u32| space.from_srgb_u8(((v >> shift) & 0xff) as u8);
    Some(Vec3::new(channel(16), channel(8), channel(0)))
}

/// Whether `s` is a complete six-digit hex colour (committed while typing;
/// the three-digit form waits for Enter because it is also the start of a
/// six-digit one).
pub fn is_complete_hex(s: &str) -> bool {
    let h = s.trim().trim_start_matches('#');
    h.len() == 6 && h.chars().all(|c| c.is_ascii_hexdigit())
}

/// The `#RRGGBB` text of a colour stored in `space`; the same numbers the
/// colour picker shows. HDR values (above 1) show their normalized hue.
pub fn hex_in(c: Vec3, space: ColorSpace) -> String {
    let [r, g, b] = c.to_array().map(|v| space.to_srgb_u8(v));
    format!("#{r:02X}{g:02X}{b:02X}")
}

/// The colour a typed hex value gives a field holding `current`: the typed
/// hue, scaled by the field's HDR intensity when it was brighter than 1 (an
/// emissive of 4 × orange typed as `#00FF00` stays 4 × as bright).
pub fn apply_typed(current: Vec3, typed: Vec3) -> Vec3 {
    let peak = current.max_element();
    if peak.is_finite() && peak > 1.0 {
        typed * peak
    } else {
        typed
    }
}

/// The text a hex field shows for `c`: the normalized hue of an HDR colour.
fn shown_hex(c: Vec3, space: ColorSpace) -> String {
    let peak = c.max_element();
    if peak.is_finite() && peak > 1.0 {
        hex_in(c / peak, space)
    } else {
        hex_in(c, space)
    }
}

/// Outcome of one frame of hex editing (pure, see [`hex_step`]).
#[derive(Clone, Debug, PartialEq)]
pub struct HexStep {
    /// The colour to store, when the text commits a new one.
    pub commit: Option<Vec3>,
    /// Text to keep for the next frame (`None` = show the stored colour).
    pub keep: Option<String>,
}

/// The commit rules of the hex field for one frame: `current` is the stored
/// colour, `base` the colour when editing began (its HDR intensity scales
/// the typed hue, so committing a value never changes the scale of the
/// next frame's), `text` what the field holds after this frame's typing,
/// `focused` whether it still has keyboard focus and `ended` whether
/// editing ended this frame (Enter, Tab, a click elsewhere).
pub fn hex_step(
    current: Vec3,
    base: Vec3,
    text: &str,
    focused: bool,
    ended: bool,
    space: ColorSpace,
) -> HexStep {
    let parsed = parse_hex_in(text, space).map(|v| apply_typed(base, v));
    let differs = |v: &Vec3| !v.abs_diff_eq(current, 1e-7);
    if focused && !ended {
        let commit = parsed
            .filter(|_| is_complete_hex(text))
            .filter(|v| differs(v));
        return HexStep {
            commit,
            keep: Some(text.to_string()),
        };
    }
    HexStep {
        commit: if ended {
            parsed.filter(|v| differs(v))
        } else {
            None
        },
        keep: None,
    }
}

/// The editable hex field for a colour stored in `space`. `salt` tells the
/// fields of one panel apart (the row label is enough).
pub fn hex_field(ui: &mut Ui, salt: &str, c: &mut Vec3, space: ColorSpace) -> bool {
    let id = ui.make_persistent_id(("hex", salt));
    let edit_id = id.with("edit");
    let base_id = id.with("base");
    let stored: Option<String> = ui.data(|d| d.get_temp::<String>(id));
    // The colour when editing began (kept while the text is being edited).
    let base: Vec3 = ui.data(|d| d.get_temp::<Vec3>(base_id)).unwrap_or(*c);
    // A colour that differs between the selected objects shows "—", and any
    // colour typed in counts (even the primary's own).
    let mixed = super::mixed::current(ui) != 0;
    let mut text = stored.unwrap_or_else(|| {
        if mixed {
            super::mixed::DASH.to_string()
        } else {
            shown_hex(*c, space)
        }
    });
    let r = ui.add(
        egui::TextEdit::singleline(&mut text)
            .id(edit_id)
            .font(egui::TextStyle::Monospace)
            .char_limit(7)
            .desired_width(74.0)
            .text_color(PALETTE.text_dim),
    );
    let focused = r.has_focus();
    // Escape abandons the typed text; Enter, Tab and clicks elsewhere apply it.
    let cancelled = ui.input(|i| i.key_pressed(egui::Key::Escape));
    let ended = r.lost_focus() && !cancelled;
    let current = if mixed { Vec3::splat(f32::NAN) } else { *c };
    let step = hex_step(current, base, &text, focused && !cancelled, ended, space);
    match step.keep {
        Some(t) => ui.data_mut(|d| {
            d.insert_temp(id, t);
            d.insert_temp(base_id, base);
        }),
        None => ui.data_mut(|d| {
            d.remove::<String>(id);
            d.remove::<Vec3>(base_id);
        }),
    }
    r.on_hover_text(
        "Hex colour (sRGB, as on screen). A full #RRGGBB applies as you type; Enter applies #RGB too.",
    );
    match step.commit {
        Some(v) if v.is_finite() => {
            *c = v;
            true
        }
        _ => false,
    }
}

/// A display-space colour as 8-bit sRGB channels.
fn display_srgb(c: Vec3) -> [u8; 3] {
    c.to_array().map(|v| ColorSpace::Display.to_srgb_u8(v))
}

/// The RGB swatch (opens the picker) followed by the hex field. Returns
/// true when the colour changed.
pub fn color3(ui: &mut Ui, salt: &str, c: &mut Vec3, space: ColorSpace) -> bool {
    let mut changed = match space {
        ColorSpace::Linear => {
            let mut rgb = [c.x, c.y, c.z];
            let changed = egui::color_picker::color_edit_button_rgb(ui, &mut rgb).changed();
            let next = Vec3::from_array(rgb);
            if changed && next.is_finite() {
                *c = next;
                true
            } else {
                false
            }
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
    changed |= hex_field(ui, salt, c, space);
    mixed_mark(ui, changed);
    changed
}

/// Marks a colour set on a mixed row (see [`super::mixed`]) and draws the
/// dash over the swatch of a mixed colour.
fn mixed_mark(ui: &Ui, changed: bool) {
    if super::mixed::current(ui) == 0 {
        return;
    }
    if changed {
        super::mixed::touch(ui, super::mixed::ALL, true);
    }
    // The swatch is the first widget of the row.
    let rect = ui.min_rect();
    let swatch = egui::Rect::from_min_size(rect.min, ui.spacing().interact_size);
    ui.painter()
        .rect_filled(swatch.shrink(2.0), 2.0, PALETTE.bg_deep);
    ui.painter().text(
        swatch.center(),
        egui::Align2::CENTER_CENTER,
        super::mixed::DASH,
        egui::FontId::proportional(13.0),
        PALETTE.text,
    );
}

/// The RGBA swatch (straight alpha) followed by the hex field (which keeps
/// the alpha). Returns true when the colour changed.
pub fn color4(ui: &mut Ui, salt: &str, c: &mut Vec4, space: ColorSpace) -> bool {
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
    if hex_field(ui, salt, &mut rgb, space) {
        *c = rgb.extend(c.w);
        changed = true;
    }
    mixed_mark(ui, changed);
    changed
}

/// The linear RGBA picker of [`color4`]. Returns true when it changed.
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

#[cfg(test)]
mod tests {
    use super::*;

    const L: ColorSpace = ColorSpace::Linear;

    #[test]
    fn a_complete_hex_commits_while_typing() {
        let white = Vec3::ONE;
        // Partial input waits.
        let s = hex_step(white, white, "#FF8", true, false, L);
        assert_eq!(s.commit, None);
        assert_eq!(s.keep.as_deref(), Some("#FF8"));
        // Six digits apply at once and the text stays in the field.
        let s = hex_step(white, white, "#FF8020", true, false, L);
        assert_eq!(hex_in(s.commit.unwrap(), L), "#FF8020");
        assert_eq!(s.keep.as_deref(), Some("#FF8020"));
        // Without the '#' too.
        assert!(
            hex_step(white, white, "ff8020", true, false, L)
                .commit
                .is_some()
        );
    }

    #[test]
    fn ending_the_edit_commits_short_forms_and_drops_garbage() {
        let white = Vec3::ONE;
        let s = hex_step(white, white, "#F80", false, true, L);
        assert_eq!(hex_in(s.commit.unwrap(), L), "#FF8800");
        assert_eq!(s.keep, None, "the field shows the stored colour again");
        let s = hex_step(white, white, "#GG0000", false, true, L);
        assert_eq!(s.commit, None);
        assert_eq!(s.keep, None);
        // Not focused and not ending: nothing (another field is edited).
        let s = hex_step(white, white, "#000000", false, false, L);
        assert_eq!(
            s,
            HexStep {
                commit: None,
                keep: None
            }
        );
        // Typing the colour it already has is not a change.
        let s = hex_step(white, white, "#FFFFFF", false, true, L);
        assert_eq!(s.commit, None);
    }

    #[test]
    fn hdr_colours_keep_their_intensity() {
        let hdr = Vec3::new(4.0, 2.0, 0.0);
        assert_eq!(shown_hex(hdr, L), hex_in(Vec3::new(1.0, 0.5, 0.0), L));
        let s = hex_step(hdr, hdr, "#00FF00", true, false, L);
        let v = s.commit.unwrap();
        assert!((v - Vec3::new(0.0, 4.0, 0.0)).length() < 1e-5, "{v}");
        assert_eq!(apply_typed(Vec3::splat(0.5), Vec3::X), Vec3::X);
    }

    #[test]
    fn a_typed_hdr_colour_stays_put_while_the_field_has_focus() {
        // The intensity comes from the colour when editing began, not from
        // the value committed a frame ago (which drifted 1.73, 0.37, 0.216…).
        let base = Vec3::new(8.0, 4.0, 0.0);
        let mut c = base;
        let mut seen = Vec::new();
        for _ in 0..5 {
            if let Some(v) = hex_step(c, base, "#808080", true, false, L).commit {
                c = v;
            }
            seen.push(c);
        }
        assert!(seen.iter().all(|v| *v == seen[0]), "{seen:?}");
        let grey = parse_hex("#808080").unwrap() * 8.0;
        assert!((seen[0] - grey).length() < 1e-5, "{seen:?}");
        // Ending the edit commits nothing new either.
        assert_eq!(hex_step(c, base, "#808080", false, true, L).commit, None);
    }

    #[test]
    fn hex_parsing_is_strict() {
        assert!(parse_hex("#12").is_none());
        assert!(
            parse_hex("+12345").is_none(),
            "from_str_radix accepts a sign"
        );
        assert!(parse_hex("zzzzzz").is_none());
        assert!(is_complete_hex(" #a0B0c0 "));
        assert!(!is_complete_hex("#a0B0c"));
        assert!(!is_complete_hex("#+0B0c0"));
    }
}
