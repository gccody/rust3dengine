//! The editor's look: fonts, colours, spacing and widget styling.
//!
//! egui's stock theme is built for debug tools; an editor people spend their
//! day in needs calmer contrast, a proportional UI font with good small-size
//! hinting (Inter), a real code font (JetBrains Mono), an icon font
//! (Phosphor) and a consistent spacing scale. Everything visual is defined
//! here so panels only ever refer to semantic colours ([`Palette`]) and the
//! text styles registered by [`install`].

use egui::{
    Color32, CornerRadius, FontData, FontDefinitions, FontFamily, FontId, Margin, Shadow, Stroke,
    TextStyle, Visuals,
};

/// Semantic colours used by the editor panels.
#[derive(Clone, Copy, Debug)]
pub struct Palette {
    /// Deepest background (window, viewport letterbox, text fields).
    pub bg_deep: Color32,
    /// Panel background.
    pub bg_panel: Color32,
    /// Raised surfaces: headers, toolbars, cards.
    pub bg_raised: Color32,
    /// Hovered row / widget.
    pub bg_hover: Color32,
    /// Widget fill (buttons, drag values).
    pub widget: Color32,
    /// Hairline borders.
    pub border: Color32,
    /// Primary text.
    pub text: Color32,
    /// Secondary text (labels, hints).
    pub text_dim: Color32,
    /// Disabled / placeholder text.
    pub text_faint: Color32,
    /// Brand accent (selection, focus, primary buttons).
    pub accent: Color32,
    /// Accent background for selected rows.
    pub accent_bg: Color32,
    /// Success / play.
    pub success: Color32,
    /// Warning.
    pub warning: Color32,
    /// Error / destructive.
    pub error: Color32,
    /// X axis.
    pub axis_x: Color32,
    /// Y axis.
    pub axis_y: Color32,
    /// Z axis.
    pub axis_z: Color32,
    /// Linked prefab instances (names, markers, override strips).
    pub prefab: Color32,
}

/// The editor palette (dark).
pub const PALETTE: Palette = Palette {
    bg_deep: Color32::from_rgb(0x17, 0x18, 0x1b),
    bg_panel: Color32::from_rgb(0x1f, 0x20, 0x24),
    bg_raised: Color32::from_rgb(0x27, 0x29, 0x2e),
    bg_hover: Color32::from_rgb(0x30, 0x32, 0x38),
    widget: Color32::from_rgb(0x2c, 0x2e, 0x34),
    border: Color32::from_rgb(0x36, 0x38, 0x3f),
    text: Color32::from_rgb(0xdd, 0xdf, 0xe4),
    text_dim: Color32::from_rgb(0x9a, 0x9e, 0xa8),
    text_faint: Color32::from_rgb(0x6a, 0x6e, 0x78),
    accent: Color32::from_rgb(0xf2, 0x8c, 0x28),
    accent_bg: Color32::from_rgb(0x4a, 0x33, 0x1c),
    success: Color32::from_rgb(0x5c, 0xc9, 0x7b),
    warning: Color32::from_rgb(0xe8, 0xb8, 0x4a),
    error: Color32::from_rgb(0xec, 0x5f, 0x5f),
    axis_x: Color32::from_rgb(0xe5, 0x4d, 0x4d),
    axis_y: Color32::from_rgb(0x6c, 0xc2, 0x4a),
    axis_z: Color32::from_rgb(0x4a, 0x86, 0xe8),
    prefab: Color32::from_rgb(0x6c, 0xb4, 0xf5),
};

/// Base UI font size in points.
pub const BODY_SIZE: f32 = 13.5;
/// Height of a standard interactive row.
pub const ROW_HEIGHT: f32 = 22.0;
/// Width of the label column in property grids.
pub const LABEL_WIDTH: f32 = 150.0;

/// Text style for panel/section headings.
pub fn heading_style() -> TextStyle {
    TextStyle::Name("SectionHeading".into())
}

/// Text style for small captions (status bar, hints).
pub fn small_style() -> TextStyle {
    TextStyle::Small
}

/// Font family for semibold text.
pub fn bold_family() -> FontFamily {
    FontFamily::Name("Bold".into())
}

/// Font family that renders only icons.
pub fn icon_family() -> FontFamily {
    FontFamily::Name("Icons".into())
}

/// Font family of code with JetBrains Mono's ligatures (`->` drawn as an
/// arrow, `!=` as a crossed `=`). Only the script editor uses it, and only
/// for code outside strings and comments, when Preferences → Font
/// ligatures is on; [`FontFamily::Monospace`] never joins characters.
pub fn code_ligatures_family() -> FontFamily {
    FontFamily::Name("CodeLigatures".into())
}

/// The bytes of a TrueType/OpenType font with its glyph substitutions
/// (`GSUB`: JetBrains Mono's ligatures and contextual alternates) switched
/// off, so every character draws as itself. The table stays in the file
/// under the tag `GSUC`, which no shaper reads; that tag sorts right after
/// `GSUB`, so the table directory stays sorted. Fonts without a `GSUB`
/// table (or that do not parse) come back unchanged.
pub fn without_ligatures(font: &[u8]) -> Vec<u8> {
    let mut out = font.to_vec();
    let Some(count) = font
        .get(4..6)
        .map(|b| usize::from(u16::from_be_bytes([b[0], b[1]])))
    else {
        return out;
    };
    let tags = (0..count).map(|i| 12 + i * 16);
    if tags
        .clone()
        .any(|at| font.get(at..at + 4) == Some(b"GSUC".as_slice()))
    {
        return out;
    }
    for at in tags {
        if out.get(at..at + 4) == Some(b"GSUB".as_slice()) {
            out[at..at + 4].copy_from_slice(b"GSUC");
        }
    }
    out
}

/// Builds the font definitions: Inter for text, JetBrains Mono for code
/// (without ligatures, plus [`code_ligatures_family`] with them), Phosphor
/// for icons (as a fallback in every family so icon glyphs can be mixed
/// into any label).
pub fn fonts() -> FontDefinitions {
    let mut fonts = FontDefinitions::default();
    let add = |fonts: &mut FontDefinitions, name: &str, bytes: &'static [u8]| {
        fonts
            .font_data
            .insert(name.to_owned(), FontData::from_static(bytes).into());
    };
    add(
        &mut fonts,
        "Inter",
        include_bytes!("../../assets/fonts/Inter-Regular.ttf"),
    );
    add(
        &mut fonts,
        "InterSemiBold",
        include_bytes!("../../assets/fonts/Inter-SemiBold.ttf"),
    );
    const MONO: &[u8] = include_bytes!("../../assets/fonts/JetBrainsMono-Regular.ttf");
    fonts.font_data.insert(
        "JetBrainsMono".to_owned(),
        FontData::from_owned(without_ligatures(MONO)).into(),
    );
    add(&mut fonts, "JetBrainsMonoLigatures", MONO);
    let mut phosphor = FontData::from_static(include_bytes!("../../assets/fonts/Phosphor.ttf"));
    // Icons sit slightly low in the em box next to Inter; nudge them up.
    phosphor.tweak.y_offset_factor = 0.08;
    fonts
        .font_data
        .insert("Phosphor".to_owned(), phosphor.into());

    // The bundled fonts are subset so text fonts have no private-use
    // glyphs and the icon font has nothing else (see assets/fonts/README.md),
    // so icons and text can be mixed freely in one string.
    let prop = fonts.families.entry(FontFamily::Proportional).or_default();
    prop.insert(0, "Inter".to_owned());
    prop.insert(1, "Phosphor".to_owned());
    let mono = fonts.families.entry(FontFamily::Monospace).or_default();
    mono.insert(0, "JetBrainsMono".to_owned());
    mono.insert(1, "Phosphor".to_owned());
    fonts.families.insert(
        bold_family(),
        vec![
            "InterSemiBold".to_owned(),
            "Phosphor".to_owned(),
            "Inter".to_owned(),
        ],
    );
    fonts
        .families
        .insert(icon_family(), vec!["Phosphor".to_owned()]);
    fonts.families.insert(
        code_ligatures_family(),
        vec![
            "JetBrainsMonoLigatures".to_owned(),
            "JetBrainsMono".to_owned(),
            "Phosphor".to_owned(),
        ],
    );
    // Keep egui's bundled fonts (emoji, CJK-less fallback) after ours.
    for family in [FontFamily::Proportional, FontFamily::Monospace] {
        if let Some(list) = fonts.families.get(&family).cloned() {
            let mut bold = fonts
                .families
                .get(&bold_family())
                .cloned()
                .unwrap_or_default();
            for f in list {
                if !bold.contains(&f) {
                    bold.push(f);
                }
            }
            fonts.families.insert(bold_family(), bold);
        }
    }
    // Code with ligatures falls back like the plain code font.
    if let Some(list) = fonts.families.get(&FontFamily::Monospace).cloned() {
        let code = fonts.families.entry(code_ligatures_family()).or_default();
        for f in list {
            if !code.contains(&f) {
                code.push(f);
            }
        }
    }
    fonts
}

/// Installs fonts and the editor style into an egui context.
pub fn install(ctx: &egui::Context) {
    ctx.set_fonts(fonts());
    ctx.all_styles_mut(apply_style);
}

/// Applies the editor style to an egui style.
pub fn apply_style(style: &mut egui::Style) {
    let p = PALETTE;
    style.text_styles = [
        (TextStyle::Heading, FontId::new(17.0, bold_family())),
        (heading_style(), FontId::new(BODY_SIZE, bold_family())),
        (
            TextStyle::Body,
            FontId::new(BODY_SIZE, FontFamily::Proportional),
        ),
        (
            TextStyle::Button,
            FontId::new(BODY_SIZE, FontFamily::Proportional),
        ),
        (
            TextStyle::Small,
            FontId::new(11.5, FontFamily::Proportional),
        ),
        (
            TextStyle::Monospace,
            FontId::new(13.0, FontFamily::Monospace),
        ),
    ]
    .into();

    let s = &mut style.spacing;
    s.item_spacing = egui::vec2(6.0, 4.0);
    s.button_padding = egui::vec2(8.0, 3.0);
    s.menu_margin = Margin::same(6);
    s.window_margin = Margin::same(12);
    s.indent = 16.0;
    s.interact_size = egui::vec2(36.0, ROW_HEIGHT);
    s.combo_width = 120.0;
    s.text_edit_width = 160.0;
    s.icon_width = 14.0;
    s.icon_width_inner = 8.0;
    s.icon_spacing = 6.0;
    s.scroll.bar_width = 8.0;
    s.scroll.floating = true;
    s.slider_width = 120.0;
    s.tooltip_width = 360.0;

    style.interaction.tooltip_delay = 0.35;
    style.interaction.selectable_labels = false;

    let mut v = Visuals::dark();
    v.dark_mode = true;
    v.override_text_color = None;
    v.window_fill = p.bg_panel;
    v.panel_fill = p.bg_panel;
    v.faint_bg_color = p.bg_raised;
    v.extreme_bg_color = p.bg_deep;
    v.code_bg_color = p.bg_deep;
    v.hyperlink_color = p.accent;
    v.warn_fg_color = p.warning;
    v.error_fg_color = p.error;
    v.window_stroke = Stroke::new(1.0, p.border);
    v.window_corner_radius = CornerRadius::same(8);
    v.menu_corner_radius = CornerRadius::same(6);
    v.window_shadow = Shadow {
        offset: [0, 6],
        blur: 18,
        spread: 0,
        color: Color32::from_black_alpha(110),
    };
    v.popup_shadow = Shadow {
        offset: [0, 4],
        blur: 12,
        spread: 0,
        color: Color32::from_black_alpha(100),
    };
    v.selection.bg_fill = p.accent_bg;
    v.selection.stroke = Stroke::new(1.0, p.accent);
    v.text_cursor.stroke = Stroke::new(2.0, p.accent);
    v.striped = false;
    v.slider_trailing_fill = true;
    v.handle_shape = egui::style::HandleShape::Circle;
    v.collapsing_header_frame = false;
    v.indent_has_left_vline = true;

    let radius = CornerRadius::same(4);
    let w = &mut v.widgets;
    w.noninteractive.bg_fill = p.bg_panel;
    w.noninteractive.weak_bg_fill = p.bg_panel;
    w.noninteractive.bg_stroke = Stroke::new(1.0, p.border);
    w.noninteractive.fg_stroke = Stroke::new(1.0, p.text_dim);
    w.noninteractive.corner_radius = radius;

    w.inactive.bg_fill = p.widget;
    w.inactive.weak_bg_fill = p.widget;
    w.inactive.bg_stroke = Stroke::NONE;
    w.inactive.fg_stroke = Stroke::new(1.0, p.text);
    w.inactive.corner_radius = radius;

    w.hovered.bg_fill = p.bg_hover;
    w.hovered.weak_bg_fill = p.bg_hover;
    w.hovered.bg_stroke = Stroke::new(1.0, p.border);
    w.hovered.fg_stroke = Stroke::new(1.0, Color32::WHITE);
    w.hovered.corner_radius = radius;
    w.hovered.expansion = 0.0;

    w.active.bg_fill = p.accent_bg;
    w.active.weak_bg_fill = p.accent_bg;
    w.active.bg_stroke = Stroke::new(1.0, p.accent);
    w.active.fg_stroke = Stroke::new(1.0, Color32::WHITE);
    w.active.corner_radius = radius;
    w.active.expansion = 0.0;

    w.open.bg_fill = p.bg_hover;
    w.open.weak_bg_fill = p.bg_hover;
    w.open.bg_stroke = Stroke::new(1.0, p.border);
    w.open.fg_stroke = Stroke::new(1.0, p.text);
    w.open.corner_radius = radius;

    style.visuals = v;
}

/// Linear `[r, g, b]` in 0..1 to an sRGB egui colour.
pub fn linear_rgb(c: [f32; 3]) -> Color32 {
    let to = egui::ecolor::gamma_u8_from_linear_f32;
    Color32::from_rgb(to(c[0]), to(c[1]), to(c[2]))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// How `text` draws in `family`: each glyph's atlas rectangle.
    fn glyph_shapes(ctx: &egui::Context, text: &str, family: FontFamily) -> Vec<String> {
        let galley = ctx.fonts_mut(|f| {
            f.layout_no_wrap(text.to_owned(), FontId::new(13.0, family), Color32::WHITE)
        });
        galley.rows[0]
            .glyphs
            .iter()
            .map(|g| format!("{:?}", g.uv_rect))
            .collect()
    }

    #[test]
    fn only_the_ligature_family_joins_characters() {
        let ctx = egui::Context::default();
        ctx.set_fonts(fonts());
        ctx.run_ui(egui::RawInput::default(), |_| {})
            .textures_delta
            .clear();
        let plain = glyph_shapes(&ctx, "a -> b != c", FontFamily::Monospace);
        let joined = glyph_shapes(&ctx, "a -> b != c", code_ligatures_family());
        assert_eq!(plain.len(), joined.len(), "same columns either way");
        assert_ne!(
            plain, joined,
            "the ligature font draws `->` and `!=` joined"
        );
        // Without ligatures `-` and `>` keep their own shapes: the same
        // glyph sizes as when they stand apart.
        let size = |g: &String| {
            g.split("size:")
                .nth(1)
                .and_then(|r| r.split(']').next())
                .map(str::to_owned)
        };
        let alone = glyph_shapes(&ctx, "- >", FontFamily::Monospace);
        assert_eq!(size(&plain[2]), size(&alone[0]));
        assert_eq!(size(&plain[3]), size(&alone[2]));
        // A font without the table is untouched.
        assert_eq!(without_ligatures(b"tiny"), b"tiny".to_vec());
        // The glyphs drawn above are uploaded with the next frame.
        ctx.run_ui(egui::RawInput::default(), |_| {})
            .textures_delta
            .clear();
    }

    #[test]
    fn fonts_register_every_family() {
        let f = fonts();
        for family in [
            FontFamily::Proportional,
            FontFamily::Monospace,
            bold_family(),
            icon_family(),
        ] {
            let list = f.families.get(&family).expect("family registered");
            assert!(!list.is_empty());
            for name in list {
                assert!(f.font_data.contains_key(name), "font data for {name}");
            }
        }
        assert_eq!(f.families[&FontFamily::Proportional][0], "Inter");
        assert_eq!(f.families[&FontFamily::Proportional][1], "Phosphor");
    }

    #[test]
    fn style_uses_palette() {
        let mut s = egui::Style::default();
        apply_style(&mut s);
        assert_eq!(s.visuals.panel_fill, PALETTE.bg_panel);
        assert_eq!(s.visuals.selection.stroke.color, PALETTE.accent);
        assert!(s.text_styles.contains_key(&heading_style()));
    }

    #[test]
    fn linear_to_srgb_is_monotonic_and_clamped() {
        assert_eq!(linear_rgb([0.0, 0.0, 0.0]), Color32::BLACK);
        assert_eq!(linear_rgb([1.0, 2.0, 1.0]), Color32::WHITE);
        let a = linear_rgb([0.2, 0.2, 0.2]).r();
        let b = linear_rgb([0.4, 0.4, 0.4]).r();
        assert!(a < b);
    }
}
