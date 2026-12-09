//! Text for the game UI: fonts loaded from project assets, rich-text parsing and the text
//! layout shared by measurement (layout pass, RPC) and drawing (HUD renderer).
//!
//! Text is shaped and rasterized by egui's font system, which is deterministic on the CPU, so
//! headless screenshots match the window. The layout pass and the renderer each own an egui
//! context (a galley references the glyph atlas of the context that laid it out, so galleys
//! cannot be shared), and both build their [`egui::text::LayoutJob`]s with [`layout_job`] from
//! the same [`TextStyle`], which guarantees that measured sizes, wrap points and ellipses are
//! the ones that get drawn.
//!
//! Right-to-left and mixed-direction text is reordered into visual order before egui sees it
//! ([`super::bidi`], through [`TextMeasurer::visual`]); styles without right-to-left text are
//! passed through untouched.
//!
//! Font files are untrusted: they are size-bounded and parsed with `ab_glyph` before egui sees
//! them (egui panics on malformed fonts), and the number of loaded fonts is bounded.

use std::collections::{BTreeMap, HashMap};
use std::hash::{Hash, Hasher};
use std::sync::Arc;

use ember_core::assets::{AssetSource, normalize_path};
use ember_core::glam::{Vec2, Vec4};
use ember_core::ui::{MAX_FALLBACK_FONTS, UiHAlign, UiText, UiTextDirection};

/// Largest accepted font file.
pub const MAX_FONT_BYTES: usize = 16 << 20;
/// Most distinct fonts a game may load.
pub const MAX_FONTS: usize = 32;
/// Longest text laid out per element (longer text is truncated).
pub const MAX_TEXT_BYTES: usize = 16 * 1024;
/// Font sizes are clamped to this range (pixels).
pub const FONT_PX_RANGE: (f32, f32) = (1.0, 512.0);

/// A loaded font asset, or a fallback chain of them. Cheap to clone; equality is by key.
///
/// A chain lists faces in search order: egui takes each glyph from the first face that has
/// it, then from the built-in fonts. The built-in fonts may also stand first (a chain whose
/// primary font is the built-in one, with project fonts for the scripts it lacks).
#[derive(Clone)]
pub struct UiFont(Arc<UiFontData>);

struct UiFontData {
    key: String,
    faces: Vec<FontFace>,
}

/// One face of a [`UiFont`]: a font file, or the built-in fonts (`bytes: None`).
#[derive(Clone)]
struct FontFace {
    path: String,
    bytes: Option<Arc<[u8]>>,
}

/// Separates the face paths of a chain's key: asset paths cannot contain it
/// ([`normalize_path`] rejects it), so a chain's key never equals a single font's.
const CHAIN_SEPARATOR: char = '\0';

impl UiFont {
    /// Validates and wraps font bytes (`.ttf`/`.otf`) loaded from `key`.
    pub fn from_bytes(key: &str, bytes: Vec<u8>) -> Result<Self, String> {
        if bytes.len() > MAX_FONT_BYTES {
            return Err(format!(
                "{key}: font is larger than {} MiB",
                MAX_FONT_BYTES >> 20
            ));
        }
        ab_glyph::FontRef::try_from_slice(&bytes)
            .map_err(|e| format!("{key}: not a valid TrueType/OpenType font ({e})"))?;
        Ok(Self(Arc::new(UiFontData {
            key: key.to_string(),
            faces: vec![FontFace {
                path: key.to_string(),
                bytes: Some(bytes.into()),
            }],
        })))
    }

    /// `primary` (`None`: the built-in fonts) followed by `fallbacks` in order, without
    /// repeated faces. `None` when that is just the built-in fonts; `primary` itself when
    /// the fallbacks add nothing.
    pub fn chain(primary: Option<&UiFont>, fallbacks: &[UiFont]) -> Option<UiFont> {
        let mut faces: Vec<FontFace> = match primary {
            Some(p) => p.0.faces.clone(),
            None => vec![FontFace {
                path: String::new(),
                bytes: None,
            }],
        };
        for face in fallbacks.iter().flat_map(|f| f.0.faces.iter()) {
            if !faces.iter().any(|g| g.path == face.path) {
                faces.push(face.clone());
            }
        }
        if faces.len() == 1 {
            return primary.cloned();
        }
        let key = faces
            .iter()
            .map(|f| f.path.as_str())
            .collect::<Vec<_>>()
            .join(&CHAIN_SEPARATOR.to_string());
        Some(Self(Arc::new(UiFontData { key, faces })))
    }

    /// The asset path, or for a chain the face paths joined by NUL characters (the built-in
    /// fonts as an empty path). Also the egui font family name.
    pub fn key(&self) -> &str {
        &self.0.key
    }

    /// The asset paths of the faces in search order (`""`: the built-in fonts).
    pub fn faces(&self) -> impl Iterator<Item = &str> {
        self.0.faces.iter().map(|f| f.path.as_str())
    }

    /// The first face's font file (empty when the chain starts with the built-in fonts).
    pub fn bytes(&self) -> &[u8] {
        self.0
            .faces
            .first()
            .and_then(|f| f.bytes.as_deref())
            .unwrap_or_default()
    }
}

impl PartialEq for UiFont {
    fn eq(&self, other: &Self) -> bool {
        self.0.key == other.0.key
    }
}

impl std::fmt::Debug for UiFont {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_tuple("UiFont").field(&self.0.key).finish()
    }
}

/// egui font definitions with the default fonts plus `fonts`, each as a family named after
/// its key: its faces in order, then the default proportional fonts for missing glyphs. Font
/// files shared by several chains are registered once.
pub fn font_definitions<'a>(fonts: impl IntoIterator<Item = &'a UiFont>) -> egui::FontDefinitions {
    let mut defs = egui::FontDefinitions::default();
    // Hack (egui's bundled monospace font) covers arrows, box drawing and geometric shapes
    // (▼ ► ✓) that Ubuntu-Light lacks: game UI draws them instead of empty boxes.
    if let Some(p) = defs.families.get_mut(&egui::FontFamily::Proportional)
        && !p.iter().any(|f| f == "Hack")
    {
        p.push("Hack".to_string());
    }
    let builtin = defs
        .families
        .get(&egui::FontFamily::Proportional)
        .cloned()
        .unwrap_or_default();
    for font in fonts {
        let mut family: Vec<String> = Vec::new();
        for face in &font.0.faces {
            let names = match &face.bytes {
                Some(bytes) => {
                    if !defs.font_data.contains_key(&face.path) {
                        defs.font_data.insert(
                            face.path.clone(),
                            egui::FontData::from_owned(bytes.to_vec()).into(),
                        );
                    }
                    std::slice::from_ref(&face.path)
                }
                None => builtin.as_slice(),
            };
            for name in names {
                if !family.contains(name) {
                    family.push(name.clone());
                }
            }
        }
        for name in &builtin {
            if !family.contains(name) {
                family.push(name.clone());
            }
        }
        defs.families
            .insert(egui::FontFamily::Name(font.key().into()), family);
    }
    defs
}

/// An egui context for game-UI text: the built-in fonts of [`font_definitions`] (set before
/// any custom font loads, so measuring and drawing always use the same fallbacks).
pub fn ui_context() -> egui::Context {
    let ctx = egui::Context::default();
    ctx.set_fonts(font_definitions(std::iter::empty()));
    ctx
}

/// Most distinct fallback chains a game may use.
pub const MAX_FONT_CHAINS: usize = 64;

/// Fonts loaded from a game's assets, by path, and the fallback chains built from them.
#[derive(Default)]
pub struct UiFonts {
    loaded: BTreeMap<String, Option<UiFont>>,
    /// Chains by (primary path, fallback paths); `None` when the chain adds nothing.
    chains: BTreeMap<(String, Vec<String>), Option<UiFont>>,
    errors: Vec<String>,
}

impl std::fmt::Debug for UiFonts {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("UiFonts")
            .field("loaded", &self.loaded.len())
            .finish()
    }
}

impl UiFonts {
    /// The font at `path` (loaded on first use). `None` (with an error reported once through
    /// [`UiFonts::take_errors`]) when the path is invalid, the file is missing, too large or
    /// not a font, or too many fonts are loaded; text then uses the built-in font.
    pub fn get(&mut self, assets: &dyn AssetSource, path: &str) -> Option<UiFont> {
        if path.is_empty() {
            return None;
        }
        if let Some(f) = self.loaded.get(path) {
            return f.clone();
        }
        let result = self.load(assets, path);
        let font = match result {
            Ok(f) => Some(f),
            Err(e) => {
                self.errors.push(e);
                None
            }
        };
        self.loaded.insert(path.to_string(), font.clone());
        font
    }

    /// The font of `primary` with `fallbacks` searched in order for glyphs it lacks (both
    /// loaded on first use, at most [`MAX_FALLBACK_FONTS`] fallbacks). An empty `primary`
    /// stands for the built-in fonts. Fonts that fail to load are reported once and left out
    /// of the chain; past [`MAX_FONT_CHAINS`] distinct chains, new ones use `primary` alone.
    pub fn chain(
        &mut self,
        assets: &dyn AssetSource,
        primary: &str,
        fallbacks: &[String],
    ) -> Option<UiFont> {
        let first = self.get(assets, primary);
        let fallbacks = &fallbacks[..fallbacks.len().min(MAX_FALLBACK_FONTS)];
        if fallbacks.iter().all(|f| f.is_empty()) {
            return first;
        }
        let id = (primary.to_string(), fallbacks.to_vec());
        if let Some(c) = self.chains.get(&id) {
            return c.clone().or(first);
        }
        if self.chains.len() >= MAX_FONT_CHAINS {
            self.errors.push(format!(
                "{primary}: more than {MAX_FONT_CHAINS} font fallback chains in use"
            ));
            self.chains.insert(id, None);
            return first;
        }
        let faces: Vec<UiFont> = fallbacks
            .iter()
            .filter_map(|f| self.get(assets, f))
            .collect();
        let chain = UiFont::chain(first.as_ref(), &faces).filter(|c| Some(c) != first.as_ref());
        self.chains.insert(id, chain.clone());
        chain.or(first)
    }

    /// The font (or fallback chain) of a text element.
    pub fn for_text(&mut self, assets: &dyn AssetSource, text: &UiText) -> Option<UiFont> {
        self.chain(assets, &text.font, &text.fallback_fonts)
    }

    fn load(&self, assets: &dyn AssetSource, path: &str) -> Result<UiFont, String> {
        let norm = normalize_path(path).map_err(|e| format!("{path}: {e}"))?;
        let lower = norm.to_ascii_lowercase();
        if !(lower.ends_with(".ttf") || lower.ends_with(".otf")) {
            return Err(format!("{path}: fonts must be .ttf or .otf files"));
        }
        if self.loaded.values().filter(|f| f.is_some()).count() >= MAX_FONTS {
            return Err(format!("{path}: more than {MAX_FONTS} fonts in use"));
        }
        let bytes = assets.read(&norm).map_err(|e| format!("{path}: {e}"))?;
        UiFont::from_bytes(path, bytes)
    }

    /// Every successfully loaded font in path order, then every fallback chain.
    pub fn all(&self) -> Vec<UiFont> {
        self.loaded
            .values()
            .chain(self.chains.values())
            .flatten()
            .cloned()
            .collect()
    }

    /// Load errors since the last call.
    pub fn take_errors(&mut self) -> Vec<String> {
        std::mem::take(&mut self.errors)
    }

    /// Forgets every font and chain (they reload on next use).
    pub fn clear(&mut self) {
        self.loaded.clear();
        self.chains.clear();
    }
}

/// A run of text with one color.
#[derive(Clone, Debug, PartialEq)]
pub struct TextSection {
    /// The text.
    pub text: String,
    /// Display-space RGBA (0..1).
    pub color: Vec4,
}

/// Splits `<color=#rrggbb>…</color>` markup into sections (`#rgb`, `#rgba`, `#rrggbb` and
/// `#rrggbbaa`; spans nest). Malformed tags are kept as literal text.
pub fn parse_rich_text(text: &str, base: Vec4) -> Vec<TextSection> {
    let mut out: Vec<TextSection> = Vec::new();
    let mut stack: Vec<Vec4> = vec![base];
    let mut current = String::new();
    let mut rest = text;
    let flush = |out: &mut Vec<TextSection>, current: &mut String, color: Vec4| {
        if !current.is_empty() {
            out.push(TextSection {
                text: std::mem::take(current),
                color,
            });
        }
    };
    while let Some(i) = rest.find('<') {
        current.push_str(&rest[..i]);
        let tail = &rest[i..];
        let color = *stack.last().unwrap_or(&base);
        if let Some(after) = tail.strip_prefix("</color>") {
            if stack.len() > 1 {
                flush(&mut out, &mut current, color);
                stack.pop();
            } else {
                current.push_str("</color>");
            }
            rest = after;
            continue;
        }
        if let Some(body) = tail.strip_prefix("<color=")
            && let Some(end) = body.find('>')
            && let Some(c) = parse_hex_color(&body[..end])
        {
            flush(&mut out, &mut current, color);
            stack.push(Vec4::new(c.x, c.y, c.z, c.w * base.w));
            rest = &body[end + 1..];
            continue;
        }
        current.push('<');
        rest = &tail[1..];
    }
    current.push_str(rest);
    let color = *stack.last().unwrap_or(&base);
    flush(&mut out, &mut current, color);
    out
}

/// Parses `#rgb`, `#rgba`, `#rrggbb` or `#rrggbbaa` (the `#` and quotes are optional).
pub fn parse_hex_color(s: &str) -> Option<Vec4> {
    let s = s.trim().trim_matches('"').trim_start_matches('#');
    let digit = |c: u8| -> Option<f32> { (c as char).to_digit(16).map(|d| d as f32) };
    let b = s.as_bytes();
    let (r, g, bl, a) = match b.len() {
        3 | 4 => {
            let v: Option<Vec<f32>> = b.iter().map(|&c| digit(c).map(|d| d / 15.0)).collect();
            let v = v?;
            (v[0], v[1], v[2], v.get(3).copied().unwrap_or(1.0))
        }
        6 | 8 => {
            let pair = |i: usize| -> Option<f32> {
                Some((digit(b[i])? * 16.0 + digit(b[i + 1])?) / 255.0)
            };
            (
                pair(0)?,
                pair(2)?,
                pair(4)?,
                if b.len() == 8 { pair(6)? } else { 1.0 },
            )
        }
        _ => return None,
    };
    Some(Vec4::new(r, g, bl, a))
}

/// Truncates `text` to at most [`MAX_TEXT_BYTES`] on a character boundary.
pub fn bounded(text: &str) -> &str {
    if text.len() <= MAX_TEXT_BYTES {
        return text;
    }
    let mut cut = MAX_TEXT_BYTES;
    while !text.is_char_boundary(cut) {
        cut -= 1;
    }
    &text[..cut]
}

/// Everything that determines how a block of text is laid out.
#[derive(Clone, Debug, PartialEq)]
pub struct TextStyle {
    /// Colored runs.
    pub sections: Vec<TextSection>,
    /// Font (`None`: the built-in font).
    pub font: Option<UiFont>,
    /// Font height in pixels.
    pub size: f32,
    /// Line height multiplier (1 = the font's natural line height).
    pub line_spacing: f32,
    /// Wrap width in pixels (`f32::INFINITY`: no wrapping).
    pub wrap_width: f32,
    /// Maximum number of rows (0: unlimited); with `ellipsis` the last row ends with "…".
    pub max_rows: usize,
    /// Mark truncated text with "…" (single row truncation when not wrapping).
    pub ellipsis: bool,
    /// Alignment of rows relative to each other.
    pub align: UiHAlign,
    /// Paragraph direction (right-to-left text is reordered by [`TextMeasurer::visual`]).
    pub direction: UiTextDirection,
    /// Already in visual order with lines broken (the output of [`TextMeasurer::visual`]):
    /// drawn exactly as given.
    pub visual: bool,
}

impl TextStyle {
    /// Plain single-color text.
    pub fn plain(text: &str, size: f32, color: Vec4) -> Self {
        Self {
            sections: vec![TextSection {
                text: bounded(text).to_string(),
                color,
            }],
            font: None,
            size,
            line_spacing: 1.0,
            wrap_width: f32::INFINITY,
            max_rows: 0,
            ellipsis: false,
            align: UiHAlign::Left,
            direction: UiTextDirection::Auto,
            visual: false,
        }
    }

    /// The concatenated text.
    pub fn text(&self) -> String {
        self.sections.iter().map(|s| s.text.as_str()).collect()
    }

    fn cache_key(&self) -> u64 {
        let mut h = std::collections::hash_map::DefaultHasher::new();
        for s in &self.sections {
            s.text.hash(&mut h);
            0xffu8.hash(&mut h);
        }
        self.font.as_ref().map(UiFont::key).hash(&mut h);
        self.size.to_bits().hash(&mut h);
        self.line_spacing.to_bits().hash(&mut h);
        self.wrap_width.to_bits().hash(&mut h);
        self.max_rows.hash(&mut h);
        self.ellipsis.hash(&mut h);
        self.direction.hash(&mut h);
        self.visual.hash(&mut h);
        h.finish()
    }
}

/// Converts a display-space RGBA color to egui's (gamma-space, premultiplied) color.
pub fn color32(c: Vec4) -> egui::Color32 {
    let q = |v: f32| (v.clamp(0.0, 1.0) * 255.0).round() as u8;
    egui::Color32::from_rgba_unmultiplied(q(c.x), q(c.y), q(c.z), q(c.w))
}

/// The egui layout job for a style (shared by measurement and drawing).
pub fn layout_job(style: &TextStyle) -> egui::text::LayoutJob {
    let size = style.size.clamp(FONT_PX_RANGE.0, FONT_PX_RANGE.1);
    let family = match &style.font {
        Some(f) => egui::FontFamily::Name(f.key().into()),
        None => egui::FontFamily::Proportional,
    };
    let font_id = egui::FontId::new(size, family);
    let line_height = if (style.line_spacing - 1.0).abs() > 1e-4 {
        Some(size * 1.2 * style.line_spacing.clamp(0.1, 10.0))
    } else {
        None
    };
    let mut job = egui::text::LayoutJob::default();
    let mut total = 0usize;
    for s in &style.sections {
        let room = MAX_TEXT_BYTES.saturating_sub(total);
        if room == 0 {
            break;
        }
        let mut text = s.text.as_str();
        if text.len() > room {
            let mut cut = room;
            while !text.is_char_boundary(cut) {
                cut -= 1;
            }
            text = &text[..cut];
        }
        total += text.len();
        job.append(
            text,
            0.0,
            egui::TextFormat {
                font_id: font_id.clone(),
                color: color32(s.color),
                line_height,
                ..Default::default()
            },
        );
    }
    let wrap = style.wrap_width.is_finite();
    job.wrap = egui::text::TextWrapping {
        max_width: if wrap {
            style.wrap_width.max(1.0)
        } else {
            f32::INFINITY
        },
        max_rows: if style.max_rows == 0 {
            usize::MAX
        } else {
            style.max_rows
        },
        break_anywhere: style.ellipsis && style.max_rows == 1,
        overflow_character: style.ellipsis.then_some('…'),
    };
    job.halign = match style.align {
        UiHAlign::Left => egui::Align::LEFT,
        UiHAlign::Center => egui::Align::Center,
        UiHAlign::Right => egui::Align::RIGHT,
    };
    job
}

/// The measured extent of a laid-out text block.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct TextMetrics {
    /// Width and height of the block in pixels.
    pub size: Vec2,
    /// Number of rows.
    pub rows: usize,
}

/// Measures text with its own egui context (CPU only, deterministic). Results are cached by
/// style, so static UI costs nothing after the first frame.
pub struct TextMeasurer {
    ctx: egui::Context,
    fonts: Vec<String>,
    in_pass: bool,
    cache: HashMap<u64, TextMetrics>,
    /// Visual (reordered) styles of right-to-left text, by the logical style's key.
    visual_cache: HashMap<u64, TextStyle>,
    painter: Option<egui::Painter>,
}

impl std::fmt::Debug for TextMeasurer {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("TextMeasurer")
            .field("fonts", &self.fonts)
            .field("cached", &self.cache.len())
            .finish()
    }
}

impl Default for TextMeasurer {
    fn default() -> Self {
        Self::new()
    }
}

/// Entries kept in the measurement cache before it is reset.
const MAX_CACHED_MEASUREMENTS: usize = 8192;

impl TextMeasurer {
    /// A measurer with the built-in fonts.
    pub fn new() -> Self {
        Self {
            ctx: ui_context(),
            fonts: Vec::new(),
            in_pass: false,
            cache: HashMap::new(),
            visual_cache: HashMap::new(),
            painter: None,
        }
    }

    /// Makes `fonts` available (call before measuring; cheap when unchanged).
    pub fn set_fonts(&mut self, fonts: &[UiFont]) {
        let keys: Vec<String> = fonts.iter().map(|f| f.key().to_string()).collect();
        if keys == self.fonts {
            return;
        }
        self.finish();
        self.ctx.set_fonts(font_definitions(fonts));
        self.fonts = keys;
        self.cache.clear();
        self.visual_cache.clear();
    }

    fn painter(&mut self) -> &egui::Painter {
        if !self.in_pass {
            self.ctx.set_pixels_per_point(1.0);
            self.ctx.begin_pass(egui::RawInput::default());
            self.in_pass = true;
            self.painter = Some(egui::Painter::new(
                self.ctx.clone(),
                egui::LayerId::background(),
                egui::Rect::EVERYTHING,
            ));
        }
        self.painter.get_or_insert_with(|| {
            egui::Painter::new(
                self.ctx.clone(),
                egui::LayerId::background(),
                egui::Rect::EVERYTHING,
            )
        })
    }

    /// Lays out `style` and returns its extent. A font that is not registered with
    /// [`TextMeasurer::set_fonts`] falls back to the built-in font. Right-to-left text is
    /// measured as [`TextMeasurer::visual`] lays it out.
    pub fn measure(&mut self, style: &TextStyle) -> TextMetrics {
        let key = style.cache_key();
        if let Some(m) = self.cache.get(&key) {
            return *m;
        }
        let mut style = if super::bidi::needs_bidi(style) {
            self.visual(style)
        } else {
            style.clone()
        };
        if let Some(f) = &style.font
            && !self.fonts.iter().any(|k| k == f.key())
        {
            style.font = None;
        }
        let job = layout_job(&style);
        let galley = self.painter().layout_job(job);
        let size = galley.size();
        let metrics = TextMetrics {
            size: Vec2::new(size.x, size.y),
            rows: galley.rows.len().max(1),
        };
        if self.cache.len() >= MAX_CACHED_MEASUREMENTS {
            self.cache.clear();
        }
        self.cache.insert(key, metrics);
        metrics
    }

    /// `style` in visual order, ready to draw: right-to-left and mixed-direction paragraphs
    /// are broken into lines and reordered (see [`super::bidi`]). Styles without
    /// right-to-left text come back unchanged. Results are cached.
    pub fn visual(&mut self, style: &TextStyle) -> TextStyle {
        if !super::bidi::needs_bidi(style) {
            return style.clone();
        }
        let key = style.cache_key();
        if let Some(v) = self.visual_cache.get(&key) {
            return v.clone();
        }
        let font = style.font.clone();
        let parsed = font
            .as_ref()
            .and_then(|f| ab_glyph::FontRef::try_from_slice(f.bytes()).ok());
        let covered = parsed.as_ref().map(|f| {
            move |c: char| {
                use ab_glyph::Font as _;
                f.glyph_id(c).0 != 0
            }
        });
        let size = style.size;
        let line_spacing = style.line_spacing;
        let mut measure = |text: &str| self.raw_width(font.as_ref(), size, line_spacing, text);
        let v = super::bidi::visual_style(
            style,
            covered.as_ref().map(|c| c as &dyn Fn(char) -> bool),
            &mut measure,
        );
        if self.visual_cache.len() >= MAX_CACHED_MEASUREMENTS {
            self.visual_cache.clear();
        }
        self.visual_cache.insert(key, v.clone());
        v
    }

    /// Width of `text` laid out as one run in logical order (no reordering).
    pub fn raw_width(
        &mut self,
        font: Option<&UiFont>,
        size: f32,
        line_spacing: f32,
        text: &str,
    ) -> f32 {
        if text.is_empty() {
            return 0.0;
        }
        let mut style = TextStyle::plain(text, size, Vec4::ONE);
        style.font = font.cloned();
        style.line_spacing = line_spacing;
        style.visual = true;
        self.measure(&style).size.x
    }

    /// Height of one row of text at `size` pixels with `line_spacing`.
    pub fn row_height(&mut self, font: Option<&UiFont>, size: f32, line_spacing: f32) -> f32 {
        let mut style = TextStyle::plain("Ag", size, Vec4::ONE);
        style.font = font.cloned();
        style.line_spacing = line_spacing;
        self.measure(&style).size.y.max(1.0)
    }

    /// Width of `text` on one line (for caret placement).
    pub fn line_width(&mut self, font: Option<&UiFont>, size: f32, text: &str) -> f32 {
        if text.is_empty() {
            return 0.0;
        }
        let mut style = TextStyle::plain(text, size, Vec4::ONE);
        style.font = font.cloned();
        self.measure(&style).size.x
    }

    /// Ends the measuring pass (call once the frame's layout is done).
    pub fn finish(&mut self) {
        if self.in_pass {
            self.painter = None;
            // Glyphs rasterized while measuring stay in this context's atlas; nothing is drawn.
            let mut output = self.ctx.end_pass();
            output.textures_delta.clear();
            self.in_pass = false;
        }
    }
}

/// The largest font size in `min..=max` (half-pixel steps) at which `fits` holds, or `min`.
pub fn shrink_to_fit(min: f32, max: f32, mut fits: impl FnMut(f32) -> bool) -> f32 {
    let (lo_px, hi_px) = (min.max(FONT_PX_RANGE.0), max.max(min).min(FONT_PX_RANGE.1));
    if fits(hi_px) {
        return hi_px;
    }
    // Binary search over half-pixel steps: deterministic and at most ~11 layouts.
    let steps = ((hi_px - lo_px) * 2.0).floor() as i64;
    let (mut lo, mut hi) = (0i64, steps);
    while lo < hi {
        let mid = (lo + hi + 1) / 2;
        if fits(lo_px + mid as f32 * 0.5) {
            lo = mid;
        } else {
            hi = mid - 1;
        }
    }
    lo_px + lo as f32 * 0.5
}

#[cfg(test)]
mod tests {
    use super::*;

    fn white() -> Vec4 {
        Vec4::ONE
    }

    #[test]
    fn rich_text_spans() {
        let s = parse_rich_text("a<color=#ff0000>b<color=#00f>c</color>d</color>e", white());
        let texts: Vec<&str> = s.iter().map(|x| x.text.as_str()).collect();
        assert_eq!(texts, ["a", "b", "c", "d", "e"]);
        assert_eq!(s[1].color, Vec4::new(1.0, 0.0, 0.0, 1.0));
        assert_eq!(s[2].color, Vec4::new(0.0, 0.0, 1.0, 1.0));
        assert_eq!(s[3].color, Vec4::new(1.0, 0.0, 0.0, 1.0));
        assert_eq!(s[4].color, white());
        // Malformed markup stays literal.
        let s = parse_rich_text("<b>x</color> <color=nope>y", white());
        assert_eq!(s.len(), 1);
        assert_eq!(s[0].text, "<b>x</color> <color=nope>y");
        // Base alpha multiplies span alpha.
        let s = parse_rich_text("<color=#ffffff80>z", Vec4::new(1.0, 1.0, 1.0, 0.5));
        assert!((s[0].color.w - 0.5 * 128.0 / 255.0).abs() < 1e-6);
        assert!(parse_rich_text("", white()).is_empty());
    }

    #[test]
    fn hex_colors() {
        assert_eq!(parse_hex_color("#fff"), Some(Vec4::ONE));
        assert_eq!(
            parse_hex_color("000000"),
            Some(Vec4::new(0.0, 0.0, 0.0, 1.0))
        );
        assert_eq!(parse_hex_color("#00000000"), Some(Vec4::ZERO));
        assert_eq!(parse_hex_color("#12"), None);
        assert_eq!(parse_hex_color("#gggggg"), None);
    }

    #[test]
    fn bounded_cuts_on_char_boundaries() {
        let long = "é".repeat(MAX_TEXT_BYTES);
        let b = bounded(&long);
        assert!(b.len() <= MAX_TEXT_BYTES);
        assert!(long.is_char_boundary(b.len()));
        assert_eq!(bounded("short"), "short");
    }

    #[test]
    fn invalid_fonts_are_rejected() {
        assert!(UiFont::from_bytes("x.ttf", vec![0u8; 64]).is_err());
        assert!(UiFont::from_bytes("x.ttf", vec![0u8; MAX_FONT_BYTES + 1]).is_err());
    }

    #[test]
    fn wrapping_alignment_and_ellipsis() {
        let mut m = TextMeasurer::new();
        let line = TextStyle::plain("hello world hello world", 20.0, white());
        let one = m.measure(&line);
        assert_eq!(one.rows, 1);
        let mut wrapped = line.clone();
        wrapped.wrap_width = one.size.x * 0.6;
        let w = m.measure(&wrapped);
        assert!(w.rows >= 2, "{w:?}");
        assert!(w.size.x <= wrapped.wrap_width + 0.5);
        assert!(w.size.y > one.size.y * 1.5);
        // Ellipsis limits the rows.
        let mut clipped = wrapped.clone();
        clipped.max_rows = 1;
        clipped.ellipsis = true;
        let c = m.measure(&clipped);
        assert_eq!(c.rows, 1);
        assert!(c.size.x <= wrapped.wrap_width + 0.5);
        // Single-line ellipsis truncates anywhere.
        let mut single = line.clone();
        single.wrap_width = one.size.x / 3.0;
        single.max_rows = 1;
        single.ellipsis = true;
        let s = m.measure(&single);
        assert_eq!(s.rows, 1);
        assert!(s.size.x <= single.wrap_width + 0.5, "{s:?}");
        // Alignment does not change the extent.
        let mut centered = wrapped.clone();
        centered.align = UiHAlign::Center;
        assert!((m.measure(&centered).size.y - w.size.y).abs() < 0.01);
        // Line spacing grows the block.
        let mut spaced = wrapped.clone();
        spaced.line_spacing = 2.0;
        assert!(m.measure(&spaced).size.y > w.size.y * 1.4);
        m.finish();
        // Bigger fonts are wider; measurements are cached and stable.
        let big = TextStyle::plain("hello world hello world", 40.0, white());
        assert!(m.measure(&big).size.x > one.size.x * 1.8);
        assert_eq!(m.measure(&line), one);
        m.finish();
    }

    #[test]
    fn shrink_finds_the_largest_fitting_size() {
        let mut m = TextMeasurer::new();
        let width_at = |m: &mut TextMeasurer, px: f32| {
            m.measure(&TextStyle::plain("Shrink me to fit", px, white()))
                .size
                .x
        };
        let target = width_at(&mut m, 30.0);
        let px = shrink_to_fit(8.0, 60.0, |px| width_at(&mut m, px) <= target + 0.01);
        assert!((29.0..=31.0).contains(&px), "{px}");
        assert!(width_at(&mut m, px) <= target + 0.01);
        // Nothing fits: the minimum.
        assert_eq!(shrink_to_fit(8.0, 60.0, |_| false), 8.0);
        // Everything fits: the maximum.
        assert_eq!(shrink_to_fit(8.0, 60.0, |_| true), 60.0);
        m.finish();
    }

    #[test]
    fn custom_fonts_change_metrics() {
        let bytes = std::fs::read(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../projects/sandbox/assets/fonts/JetBrainsMono-Regular.ttf"
        ))
        .unwrap();
        let font = UiFont::from_bytes("assets/fonts/JetBrainsMono-Regular.ttf", bytes).unwrap();
        let mut m = TextMeasurer::new();
        m.set_fonts(std::slice::from_ref(&font));
        let mut mono = TextStyle::plain("iiii", 20.0, white());
        mono.font = Some(font.clone());
        let mut mono_w = TextStyle::plain("WWWW", 20.0, white());
        mono_w.font = Some(font);
        let (a, b) = (m.measure(&mono).size.x, m.measure(&mono_w).size.x);
        assert!((a - b).abs() < 0.5, "monospace: {a} vs {b}");
        let prop_i = m.measure(&TextStyle::plain("iiii", 20.0, white())).size.x;
        let prop_w = m.measure(&TextStyle::plain("WWWW", 20.0, white())).size.x;
        assert!(prop_w > prop_i * 1.5, "proportional: {prop_i} vs {prop_w}");
        m.finish();
    }

    fn sandbox_assets() -> ember_core::assets::FsAssetSource {
        ember_core::assets::FsAssetSource::new(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../projects/sandbox"
        ))
    }

    const HEBREW: &str = "assets/fonts/NotoSansHebrew-Regular.ttf";
    const MONO: &str = "assets/fonts/JetBrainsMono-Regular.ttf";

    /// Width of `text` in `font` with the measurer knowing `fonts`.
    fn width(m: &mut TextMeasurer, font: Option<&UiFont>, text: &str) -> f32 {
        let mut style = TextStyle::plain(text, 20.0, white());
        style.font = font.cloned();
        m.measure(&style).size.x
    }

    #[test]
    fn fallback_chains_take_missing_glyphs_from_the_next_face() {
        let assets = sandbox_assets();
        let mut fonts = UiFonts::default();
        // Noto Sans Hebrew has no Latin letters: alone, they come from the built-in
        // (proportional) font; with JetBrains Mono as fallback, from the monospace one.
        let hebrew = fonts.get(&assets, HEBREW).unwrap();
        let chain = fonts.chain(&assets, HEBREW, &[MONO.to_string()]).unwrap();
        assert_eq!(chain.faces().collect::<Vec<_>>(), [HEBREW, MONO]);
        assert_ne!(chain, hebrew);
        let mut m = TextMeasurer::new();
        m.set_fonts(&fonts.all());
        let (i, w) = (
            width(&mut m, Some(&hebrew), "iiii"),
            width(&mut m, Some(&hebrew), "WWWW"),
        );
        assert!(w > i * 1.5, "built-in fallback is proportional: {i} vs {w}");
        let (i, w) = (
            width(&mut m, Some(&chain), "iiii"),
            width(&mut m, Some(&chain), "WWWW"),
        );
        assert!((i - w).abs() < 0.5, "the mono fallback is used: {i} vs {w}");
        // Hebrew still comes from the primary face, and a mixed line is the sum of its runs.
        let aleph = width(&mut m, Some(&hebrew), "אבג");
        assert!((width(&mut m, Some(&chain), "אבג") - aleph).abs() < 0.5);
        let mixed = width(&mut m, Some(&chain), "iiiiאבג");
        assert!(
            (mixed - (i + aleph)).abs() < 1.0,
            "{mixed} vs {}",
            i + aleph
        );
        // Measuring is deterministic and cached per chain.
        assert_eq!(width(&mut m, Some(&chain), "iiii"), i);
        m.finish();
        assert!(fonts.take_errors().is_empty());
    }

    #[test]
    fn chains_are_shared_deduplicated_and_tolerate_missing_fonts() {
        let assets = sandbox_assets();
        let mut fonts = UiFonts::default();
        let a = fonts.chain(&assets, HEBREW, &[MONO.to_string()]).unwrap();
        let b = fonts.chain(&assets, HEBREW, &[MONO.to_string()]).unwrap();
        assert!(Arc::ptr_eq(&a.0, &b.0), "one chain per (font, fallbacks)");
        // Repeated faces are dropped; a fallback equal to the primary adds nothing.
        let same = fonts
            .chain(&assets, MONO, &[MONO.to_string(), String::new()])
            .unwrap();
        assert_eq!(same.key(), MONO);
        // A missing fallback is reported once and left out.
        let partial = fonts
            .chain(
                &assets,
                HEBREW,
                &["assets/fonts/Missing.ttf".to_string(), MONO.to_string()],
            )
            .unwrap();
        assert_eq!(partial, a);
        assert_eq!(fonts.take_errors().len(), 1);
        // The built-in font can come first.
        let builtin_first = fonts.chain(&assets, "", &[MONO.to_string()]).unwrap();
        assert_eq!(builtin_first.faces().collect::<Vec<_>>(), ["", MONO]);
        assert!(builtin_first.bytes().is_empty());
        assert!(fonts.chain(&assets, "", &[]).is_none());
        // Chain keys never equal a single font's key, and every family is registered.
        let all = fonts.all();
        let defs = font_definitions(&all);
        for f in &all {
            let family = &defs.families[&egui::FontFamily::Name(f.key().into())];
            assert!(family.iter().any(|n| n == "Ubuntu-Light"), "{family:?}");
        }
        let chain_family = &defs.families[&egui::FontFamily::Name(a.key().into())];
        assert_eq!(&chain_family[..2], [HEBREW, MONO]);
        let builtin_family = &defs.families[&egui::FontFamily::Name(builtin_first.key().into())];
        assert_eq!(
            builtin_family.first().map(String::as_str),
            Some("Ubuntu-Light")
        );
        assert!(builtin_family.iter().position(|n| n == MONO) > Some(0));
        // Font files are registered once, however many chains use them.
        assert_eq!(
            defs.font_data.keys().filter(|k| k.as_str() == MONO).count(),
            1
        );
        // The built-in-first chain draws Latin text with the built-in font.
        let mut m = TextMeasurer::new();
        m.set_fonts(&all);
        assert_eq!(
            width(&mut m, Some(&builtin_first), "iiii"),
            width(&mut m, None, "iiii")
        );
        m.finish();
    }

    #[test]
    fn fallback_lists_and_chain_counts_are_bounded() {
        let assets = sandbox_assets();
        let mut fonts = UiFonts::default();
        // Fallbacks past the limit are ignored (the mono font is the 9th entry).
        let mut many = vec![HEBREW.to_string(); MAX_FALLBACK_FONTS];
        many.push(MONO.to_string());
        assert!(
            fonts
                .chain(&assets, "", &many)
                .unwrap()
                .faces()
                .all(|f| f != MONO)
        );
        // That was one chain; fill up to the limit with distinct fallback lists (empty
        // entries in the positions of the bits of `i`).
        for i in 1..MAX_FONT_CHAINS {
            let list: Vec<String> = (0..MAX_FALLBACK_FONTS)
                .map(|b| if i >> b & 1 == 1 { MONO } else { "" }.to_string())
                .collect();
            assert!(fonts.chain(&assets, "", &list).is_some());
        }
        fonts.take_errors();
        // Past the limit, a new chain falls back to its primary font with one error.
        let over = fonts.chain(&assets, HEBREW, &[MONO.to_string(), MONO.to_string()]);
        assert_eq!(over.map(|f| f.key().to_string()).as_deref(), Some(HEBREW));
        assert_eq!(fonts.take_errors().len(), 1);
    }
}
