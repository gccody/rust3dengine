//! Right-to-left and mixed-direction text (Hebrew, Arabic) for the game UI.
//!
//! egui lays text out left to right in the order it is given. Its shaper (harfrust) already
//! reverses and joins a run it guesses to be right-to-left, but it guesses per run of one font
//! from the first character's script, wraps lines in that order and never reorders runs, so
//! mixed text ("score: 10 נקודות"), text whose punctuation comes from a fallback font, and
//! wrapped right-to-left paragraphs come out wrong. This module turns a [`TextStyle`] into a
//! *visual* one that egui can draw as is:
//!
//! 1. The paragraph direction comes from [`UiTextDirection`] (`Auto`: the first strong
//!    character, UAX #9 rules P2–P3).
//! 2. Lines are broken here, in logical order, at the same kind of opportunities egui uses
//!    (after spaces, anywhere inside a word longer than the line), with widths measured by the
//!    caller; `max_rows` and the ellipsis are applied to the logical text, so "…" ends up at
//!    the visual end of a right-to-left line.
//! 3. Each line is reordered with the Unicode bidirectional algorithm (`unicode-bidi`) into
//!    level runs in visual order. Every run is split where the color or the font egui will pick
//!    changes, so each section egui shapes is exactly one shaper run; a section egui's shaper
//!    will shape in the run's direction is passed in logical order (it reverses and joins
//!    Arabic letters itself), any other is reversed here (by grapheme, mirroring brackets).
//! 4. Right-to-left paragraphs swap `Left` and `Right` alignment (alignment is in reading
//!    direction), and the result is marked [`TextStyle::visual`] with wrapping turned off.
//!
//! Text without right-to-left characters in an `Auto` or `LeftToRight` element skips all of
//! this ([`needs_bidi`] is one pass over the characters), so it costs nothing.
//!
//! Text fields keep their text in logical order; [`FieldLine`] maps a logical caret or
//! selection to positions on the visual line and a pointer position back to a caret.

use std::ops::Range;

use ember_core::glam::Vec4;
use ember_core::ui::{UiHAlign, UiTextDirection};
use unicode_bidi::{BidiClass, BidiInfo, Level, bidi_class};
use unicode_segmentation::UnicodeSegmentation;

use super::text::{TextSection, TextStyle};

/// Does `c` start or force right-to-left text (a Hebrew or Arabic letter, RLM, RLE, RLO, RLI)?
pub fn is_rtl_char(c: char) -> bool {
    // Fast path: everything below Hebrew is left-to-right or neutral.
    if (c as u32) < 0x0590 {
        return false;
    }
    matches!(
        bidi_class(c),
        BidiClass::R | BidiClass::AL | BidiClass::RLE | BidiClass::RLO | BidiClass::RLI
    )
}

/// Does `text` contain a right-to-left character?
pub fn has_rtl(text: &str) -> bool {
    text.chars().any(is_rtl_char)
}

/// Is the paragraph direction of `text` right to left? `Auto` takes the first strong
/// character (left-to-right when there is none).
pub fn base_is_rtl(text: &str, direction: UiTextDirection) -> bool {
    match direction {
        UiTextDirection::LeftToRight => false,
        UiTextDirection::RightToLeft => true,
        UiTextDirection::Auto => {
            for c in text.chars() {
                match bidi_class(c) {
                    BidiClass::L => return false,
                    BidiClass::R | BidiClass::AL => return true,
                    _ => {}
                }
            }
            false
        }
    }
}

/// Does `style` need reordering (it is not visual yet and has right-to-left text or a
/// right-to-left direction)?
pub fn needs_bidi(style: &TextStyle) -> bool {
    !style.visual
        && (style.direction == UiTextDirection::RightToLeft
            || style.sections.iter().any(|s| has_rtl(&s.text)))
}

/// Would egui's shaper lay `text` out right to left? It decides per run from the first
/// character with a real script, exactly like this (same crate and version).
fn shaper_rtl(text: &str) -> bool {
    let mut b = harfrust::UnicodeBuffer::new();
    b.push_str(text);
    b.guess_segment_properties();
    b.direction() == harfrust::Direction::RightToLeft
}

/// The mirror image of a paired bracket (`(` ↔ `)`), for characters this module reverses
/// itself in right-to-left runs (the shaper mirrors the ones it reverses).
fn mirrored(c: char) -> char {
    match c {
        '(' => ')',
        ')' => '(',
        '[' => ']',
        ']' => '[',
        '{' => '}',
        '}' => '{',
        '<' => '>',
        '>' => '<',
        '«' => '»',
        '»' => '«',
        '‹' => '›',
        '›' => '‹',
        _ => c,
    }
}

/// `text` with its grapheme clusters in reverse order (each cluster's own characters keep
/// their order, so combining marks stay on their base), brackets mirrored when `mirror`.
fn reverse_graphemes(text: &str, mirror: bool) -> String {
    let mut out = String::with_capacity(text.len());
    for g in text.graphemes(true).rev() {
        if mirror {
            out.extend(g.chars().map(mirrored));
        } else {
            out.push_str(g);
        }
    }
    out
}

/// One line of logical text with its colors.
#[derive(Clone, Debug, Default, PartialEq)]
struct Line {
    text: String,
    /// Color runs: (byte offset in `text`, color), ascending, the first at 0.
    colors: Vec<(usize, Vec4)>,
}

impl Line {
    fn color_at(&self, byte: usize) -> Vec4 {
        self.colors
            .iter()
            .rev()
            .find(|(start, _)| *start <= byte)
            .or(self.colors.first())
            .map_or(Vec4::ONE, |(_, c)| *c)
    }

    fn push(&mut self, text: &str, color: Vec4) {
        if text.is_empty() {
            return;
        }
        if self.colors.last().is_none_or(|(_, c)| *c != color) {
            self.colors.push((self.text.len(), color));
        }
        self.text.push_str(text);
    }

    fn trim_end(&mut self) {
        let keep = self.text.trim_end().len();
        self.text.truncate(keep);
        self.colors
            .retain(|(start, _)| *start < keep || *start == 0);
    }
}

/// Splits the sections' logical text into paragraphs (at `\n`), each a [`Line`].
fn paragraphs(sections: &[TextSection]) -> Vec<Line> {
    let mut out = vec![Line::default()];
    for s in sections {
        let mut parts = s.text.split('\n');
        if let Some(first) = parts.next()
            && let Some(last) = out.last_mut()
        {
            last.push(first, s.color);
        }
        for part in parts {
            let mut l = Line::default();
            l.push(part, s.color);
            out.push(l);
        }
    }
    out
}

/// The part of `line` in byte range `r`.
fn slice(line: &Line, r: Range<usize>) -> Line {
    let mut out = Line::default();
    let mut bounds: Vec<usize> = line.colors.iter().map(|(b, _)| *b).collect();
    bounds.push(line.text.len());
    for w in bounds.windows(2) {
        let (a, b) = (w[0].max(r.start), w[1].min(r.end));
        if a < b {
            out.push(&line.text[a..b], line.color_at(w[0]));
        }
    }
    out
}

/// Byte ranges of `text`'s break chunks: a word followed by its spaces (a line may break
/// after the spaces).
fn chunks(text: &str) -> Vec<Range<usize>> {
    let mut out = Vec::new();
    let mut start = 0;
    let mut in_space = false;
    for (i, c) in text.char_indices() {
        let space = c.is_whitespace();
        if in_space && !space {
            out.push(start..i);
            start = i;
        }
        in_space = space;
    }
    if start < text.len() {
        out.push(start..text.len());
    }
    out
}

/// Breaks a paragraph into lines no wider than `wrap` (pixels; not finite: no wrapping).
fn wrap_paragraph(para: &Line, wrap: f32, measure: &mut dyn FnMut(&str) -> f32) -> Vec<Line> {
    if !wrap.is_finite() || para.text.is_empty() {
        return vec![para.clone()];
    }
    let text = &para.text;
    let mut lines = Vec::new();
    let mut start = 0usize;
    let mut width = 0.0f32;
    let mut end = 0usize;
    for chunk in chunks(text) {
        let word = text[chunk.clone()].trim_end();
        let word_w = measure(word);
        let full_w = measure(&text[chunk.clone()]);
        if end > start && width + word_w > wrap {
            let mut l = slice(para, start..end);
            l.trim_end();
            lines.push(l);
            start = chunk.start;
            width = 0.0;
        }
        if end == start && word_w > wrap {
            // A word longer than the line breaks anywhere (by grapheme).
            let mut piece_start = chunk.start;
            let mut piece_w = 0.0f32;
            let word_end = chunk.start + word.len();
            for (gi, g) in text[chunk.start..word_end].grapheme_indices(true) {
                let at = chunk.start + gi;
                let gw = measure(g);
                if at > piece_start && piece_w + gw > wrap {
                    lines.push(slice(para, piece_start..at));
                    piece_start = at;
                    piece_w = 0.0;
                }
                piece_w += gw;
            }
            start = piece_start;
            width = piece_w + (full_w - word_w).max(0.0);
            end = chunk.end;
            continue;
        }
        width += full_w;
        end = chunk.end;
    }
    let last = slice(para, start..text.len());
    lines.push(last);
    lines
}

/// Shortens `line` until it fits `wrap` with a trailing "…" and appends it.
fn ellipsize(line: &mut Line, wrap: f32, measure: &mut dyn FnMut(&str) -> f32) {
    line.trim_end();
    let color = line.color_at(line.text.len().saturating_sub(1));
    if wrap.is_finite() {
        while !line.text.is_empty() && measure(&format!("{}…", line.text)) > wrap {
            let cut = line
                .text
                .grapheme_indices(true)
                .next_back()
                .map_or(0, |(i, _)| i);
            line.text.truncate(cut);
            line.colors.retain(|(start, _)| *start < cut || *start == 0);
            line.trim_end();
        }
    }
    line.push("…", color);
}

/// Splits `range` of `line` (one bidi level run, logical order) where the color or the font
/// egui picks changes. `covered` says whether the element's own font has a glyph for a
/// character (`None`: there is no own font, everything uses the built-in fonts).
fn segments(
    line: &Line,
    range: Range<usize>,
    covered: Option<&dyn Fn(char) -> bool>,
) -> Vec<Range<usize>> {
    let mut out = Vec::new();
    let mut start = range.start;
    let mut prev: Option<(Vec4, bool)> = None;
    for (i, c) in line.text[range.clone()].char_indices() {
        let at = range.start + i;
        let invisible = matches!(
            bidi_class(c),
            BidiClass::BN
                | BidiClass::LRE
                | BidiClass::RLE
                | BidiClass::LRO
                | BidiClass::RLO
                | BidiClass::PDF
                | BidiClass::LRI
                | BidiClass::RLI
                | BidiClass::FSI
                | BidiClass::PDI
                | BidiClass::NSM
        );
        let font = match (covered, prev) {
            (Some(_), Some((_, f))) if invisible => f,
            (Some(cov), _) => cov(c),
            (None, _) => true,
        };
        let key = (line.color_at(at), font);
        if let Some(p) = prev
            && p != key
            && at > start
        {
            out.push(start..at);
            start = at;
        }
        prev = Some(key);
    }
    if start < range.end {
        out.push(start..range.end);
    }
    out
}

/// Appends `line` in visual order to `out`.
fn reorder_line(
    line: &Line,
    base_rtl: bool,
    covered: Option<&dyn Fn(char) -> bool>,
    out: &mut Vec<TextSection>,
) {
    if line.text.is_empty() {
        return;
    }
    let level = if base_rtl { Level::rtl() } else { Level::ltr() };
    let info = BidiInfo::new(&line.text, Some(level));
    // The last section was pushed by this line and egui shapes it left to right, so another
    // left-to-right piece of the same color can join it (fewer sections to lay out).
    let mut mergeable = false;
    for para in &info.paragraphs {
        let (levels, runs) = info.visual_runs(para, para.range.clone());
        for run in runs {
            let rtl = levels.get(run.start).is_some_and(|l| l.is_rtl());
            let mut segs = segments(line, run, covered);
            if rtl {
                segs.reverse();
            }
            for seg in segs {
                let text = &line.text[seg.clone()];
                let (shown, shown_rtl) = if shaper_rtl(text) == rtl {
                    (text.to_string(), rtl)
                } else {
                    let r = reverse_graphemes(text, rtl);
                    let guess = shaper_rtl(&r);
                    (r, guess)
                };
                let color = line.color_at(seg.start);
                match out.last_mut() {
                    Some(last) if mergeable && !shown_rtl && last.color == color => {
                        last.text.push_str(&shown);
                    }
                    _ => out.push(TextSection { text: shown, color }),
                }
                mergeable = !shown_rtl;
            }
        }
    }
}

/// Reorders `style` into visual order (see the module docs). `measure` returns the width in
/// pixels of a piece of logical text in the style's font and size; `covered` whether the
/// style's own font has a glyph for a character (`None` without an own font). Styles that do
/// not [need it](needs_bidi) come back unchanged.
pub fn visual_style(
    style: &TextStyle,
    covered: Option<&dyn Fn(char) -> bool>,
    measure: &mut dyn FnMut(&str) -> f32,
) -> TextStyle {
    if !needs_bidi(style) {
        return style.clone();
    }
    let text = style.text();
    let base_rtl = base_is_rtl(&text, style.direction);
    let mut lines: Vec<Line> = Vec::new();
    // A single row with an ellipsis is cut anywhere, like egui does, not at a word.
    let single = style.ellipsis && style.max_rows == 1;
    for para in paragraphs(&style.sections) {
        if single {
            lines.push(para);
        } else {
            lines.extend(wrap_paragraph(&para, style.wrap_width, measure));
        }
    }
    if single
        && lines.len() == 1
        && style.wrap_width.is_finite()
        && measure(&lines[0].text) > style.wrap_width
        && let Some(line) = lines.first_mut()
    {
        ellipsize(line, style.wrap_width, measure);
    } else if style.max_rows > 0 && lines.len() > style.max_rows {
        lines.truncate(style.max_rows);
        if style.ellipsis
            && let Some(last) = lines.last_mut()
        {
            ellipsize(last, style.wrap_width, measure);
        }
    }
    let mut sections: Vec<TextSection> = Vec::new();
    for (i, line) in lines.iter().enumerate() {
        if i > 0 {
            let color = sections.last().map_or(Vec4::ONE, |s| s.color);
            sections.push(TextSection {
                text: "\n".into(),
                color,
            });
        }
        reorder_line(line, base_rtl, covered, &mut sections);
    }
    let align = match (base_rtl, style.align) {
        (true, UiHAlign::Left) => UiHAlign::Right,
        (true, UiHAlign::Right) => UiHAlign::Left,
        (_, a) => a,
    };
    TextStyle {
        sections,
        align,
        wrap_width: f32::INFINITY,
        max_rows: 0,
        ellipsis: false,
        visual: true,
        ..style.clone()
    }
}

/// A single line of logical text (a text field's) laid out in visual order, for mapping
/// carets and selections to x positions and back. Widths come from a `measure` callback that
/// measures a logical character range as one shaped run.
#[derive(Clone, Debug, PartialEq)]
pub struct FieldLine {
    /// Characters in logical order.
    chars: Vec<char>,
    /// Level runs in visual order: (logical character range, right to left). Empty for plain
    /// left-to-right text.
    runs: Vec<(Range<usize>, bool)>,
}

impl FieldLine {
    /// Lays out `text` in `direction`.
    pub fn new(text: &str, direction: UiTextDirection) -> Self {
        let chars: Vec<char> = text.chars().collect();
        let mut runs = Vec::new();
        let rtl_base = base_is_rtl(text, direction);
        if rtl_base || has_rtl(text) {
            let level = if rtl_base { Level::rtl() } else { Level::ltr() };
            let info = BidiInfo::new(text, Some(level));
            // Byte → char index.
            let mut char_of = vec![0usize; text.len() + 1];
            for (ci, (bi, _)) in text.char_indices().enumerate() {
                char_of[bi] = ci;
            }
            char_of[text.len()] = chars.len();
            for para in &info.paragraphs {
                let (levels, vruns) = info.visual_runs(para, para.range.clone());
                for r in vruns {
                    let rtl = levels.get(r.start).is_some_and(|l| l.is_rtl());
                    runs.push((char_of[r.start]..char_of[r.end], rtl));
                }
            }
        }
        Self { chars, runs }
    }

    /// Is the line laid out by the bidirectional algorithm (it has right-to-left text)?
    pub fn is_bidi(&self) -> bool {
        !self.runs.is_empty()
    }

    /// Number of characters.
    pub fn len(&self) -> usize {
        self.chars.len()
    }

    /// Has no characters.
    pub fn is_empty(&self) -> bool {
        self.chars.is_empty()
    }

    fn text(&self, r: Range<usize>) -> String {
        self.chars[r.start.min(self.len())..r.end.min(self.len())]
            .iter()
            .collect()
    }

    /// Width of the logical character range `r`.
    fn width(&self, r: Range<usize>, measure: &mut dyn FnMut(&str) -> f32) -> f32 {
        if r.start >= r.end {
            0.0
        } else {
            measure(&self.text(r))
        }
    }

    /// Width of the whole line.
    pub fn total_width(&self, measure: &mut dyn FnMut(&str) -> f32) -> f32 {
        if self.runs.is_empty() {
            return self.width(0..self.len(), measure);
        }
        self.runs
            .iter()
            .map(|(r, _)| self.width(r.clone(), measure))
            .sum()
    }

    /// X of the caret before logical character `caret` (after the last one at the end).
    pub fn caret_x(&self, caret: usize, measure: &mut dyn FnMut(&str) -> f32) -> f32 {
        let caret = caret.min(self.len());
        if self.runs.is_empty() {
            return self.width(0..caret, measure);
        }
        let n = self.len();
        let mut x = 0.0;
        for (r, rtl) in &self.runs {
            let inside = (r.start <= caret && caret < r.end) || (caret == n && r.end == n);
            if inside {
                return x + if *rtl {
                    self.width(caret..r.end, measure)
                } else {
                    self.width(r.start..caret, measure)
                };
            }
            x += self.width(r.clone(), measure);
        }
        x
    }

    /// X ranges covered by the logical selection `a..b` (one per visual run it touches).
    pub fn selection_spans(
        &self,
        a: usize,
        b: usize,
        measure: &mut dyn FnMut(&str) -> f32,
    ) -> Vec<(f32, f32)> {
        let (a, b) = (a.min(b).min(self.len()), a.max(b).min(self.len()));
        if a == b {
            return Vec::new();
        }
        if self.runs.is_empty() {
            return vec![(self.width(0..a, measure), self.width(0..b, measure))];
        }
        let mut out = Vec::new();
        let mut x = 0.0;
        for (r, rtl) in &self.runs {
            let (s, e) = (a.max(r.start), b.min(r.end));
            if s < e {
                let span = if *rtl {
                    (
                        x + self.width(e..r.end, measure),
                        x + self.width(s..r.end, measure),
                    )
                } else {
                    (
                        x + self.width(r.start..s, measure),
                        x + self.width(r.start..e, measure),
                    )
                };
                out.push(span);
            }
            x += self.width(r.clone(), measure);
        }
        out
    }

    /// The caret position (logical) whose x is nearest to `x`.
    pub fn caret_at(&self, x: f32, measure: &mut dyn FnMut(&str) -> f32) -> usize {
        let mut best = (f32::INFINITY, 0usize);
        for k in 0..=self.len() {
            let d = (self.caret_x(k, measure) - x).abs();
            if d < best.0 {
                best = (d, k);
            }
        }
        best.1
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Every character is 10 pixels wide.
    fn mono(s: &str) -> f32 {
        s.chars().count() as f32 * 10.0
    }

    fn style(text: &str) -> TextStyle {
        TextStyle::plain(text, 20.0, Vec4::ONE)
    }

    fn visual(st: &TextStyle) -> String {
        visual_style(st, None, &mut mono).text()
    }

    /// What egui shows for a visual style, left to right: its shaper reverses (and mirrors)
    /// the sections it guesses to be right to left.
    fn displayed(v: &TextStyle) -> String {
        v.sections
            .iter()
            .map(|s| {
                if shaper_rtl(&s.text) {
                    reverse_graphemes(&s.text, true)
                } else {
                    s.text.clone()
                }
            })
            .collect()
    }

    fn shown(text: &str) -> String {
        displayed(&visual_style(&style(text), None, &mut mono))
    }

    /// Hebrew written left to right, the way it appears on screen.
    fn rev(s: &str) -> String {
        s.chars().rev().collect()
    }

    #[test]
    fn detection() {
        assert!(!has_rtl("hello, world 123"));
        assert!(has_rtl("abc שלום"));
        assert!(has_rtl("سلام"));
        assert!(!base_is_rtl("abc שלום", UiTextDirection::Auto));
        assert!(base_is_rtl("123 שלום abc", UiTextDirection::Auto));
        assert!(base_is_rtl("abc", UiTextDirection::RightToLeft));
        assert!(!base_is_rtl("שלום", UiTextDirection::LeftToRight));
        assert!(!base_is_rtl("123 !", UiTextDirection::Auto));
        assert!(!needs_bidi(&style("plain text")));
        assert!(needs_bidi(&style("שלום")));
        let mut forced = style("abc");
        forced.direction = UiTextDirection::RightToLeft;
        assert!(needs_bidi(&forced));
        let v = visual_style(&forced, None, &mut mono);
        assert!(v.visual && !needs_bidi(&v));
        assert_eq!(v.align, UiHAlign::Right);
    }

    #[test]
    fn plain_text_is_untouched() {
        let s = style("hello world");
        assert_eq!(visual_style(&s, None, &mut mono), s);
    }

    #[test]
    fn hebrew_runs_are_left_for_the_shaper_to_reverse() {
        // A pure Hebrew word is passed in logical order: harfrust guesses it right to left
        // and reverses it itself (and joins Arabic letters, which needs logical order).
        assert!(shaper_rtl("שלום"));
        assert!(shaper_rtl("سلام"));
        assert_eq!(visual(&style("שלום")), "שלום");
        assert_eq!(shown("שלום"), rev("שלום"));
        // In a left-to-right paragraph the Hebrew run stays after the Latin one.
        assert_eq!(shown("abc שלום"), format!("abc {}", rev("שלום")));
        let v = visual_style(&style("abc שלום"), None, &mut mono);
        assert_eq!(v.align, UiHAlign::Left);
    }

    #[test]
    fn right_to_left_paragraphs_reverse_their_runs() {
        // RTL paragraph: "world" on the left, the Hebrew word on the right.
        assert_eq!(shown("שלום world"), format!("world {}", rev("שלום")));
        let v = visual_style(&style("שלום world"), None, &mut mono);
        assert_eq!(
            v.align,
            UiHAlign::Right,
            "start alignment is the right edge"
        );
        // Numbers keep their order inside right-to-left text.
        assert_eq!(
            shown("עמוד 12 מתוך 30"),
            format!("30 {} 12 {}", rev("מתוך"), rev("עמוד"))
        );
        // Brackets mirror: the parenthesis that opens the word is on its right.
        assert_eq!(
            shown("שלום (עולם)"),
            format!("({}) {}", rev("עולם"), rev("שלום"))
        );
        // A right-aligned RTL text becomes left-aligned (alignment is in reading direction).
        let mut right = style("שלום");
        right.align = UiHAlign::Right;
        assert_eq!(visual_style(&right, None, &mut mono).align, UiHAlign::Left);
    }

    #[test]
    fn colors_split_sections() {
        let st = TextStyle {
            sections: vec![
                TextSection {
                    text: "אבג ".into(),
                    color: Vec4::X,
                },
                TextSection {
                    text: "דהו".into(),
                    color: Vec4::Y,
                },
            ],
            ..style("")
        };
        let v = visual_style(&st, None, &mut mono);
        // Visual order: the second (green) word is on the left.
        assert_eq!(v.sections[0].color, Vec4::Y);
        assert_eq!(v.sections[0].text, "דהו");
        assert_eq!(v.sections.last().unwrap().color, Vec4::X);
        // Left-to-right pieces of one color are merged.
        let v = visual_style(&style("abc def שלום"), None, &mut mono);
        assert_eq!(v.sections.len(), 2, "{:?}", v.sections);
    }

    #[test]
    fn fallback_fonts_split_runs() {
        // An own font with Hebrew letters but no comma: the comma comes from a fallback font,
        // so egui shapes it as a run of its own. Each piece is its own section, in visual
        // order, and the comma still ends up on the left of the first word.
        let cov = |c: char| c != ',';
        let v = visual_style(&style("אבג, דהו"), Some(&cov), &mut mono);
        assert!(v.sections.iter().any(|s| s.text == ","), "{:?}", v.sections);
        assert_eq!(displayed(&v), format!("{} ,{}", rev("דהו"), rev("אבג")));
        // Without the split, egui would order the pieces left to right.
        let v = visual_style(&style("אבג, דהו"), None, &mut mono);
        assert_eq!(v.sections.len(), 1);
    }

    #[test]
    fn wrapping_happens_before_reordering() {
        // 3 words of 4 letters + spaces at 10 px per char, 95 px wide: two words per line.
        let mut st = style("אבגד הוזח טיכל");
        st.wrap_width = 95.0;
        let v = visual_style(&st, None, &mut mono);
        assert_eq!(v.text(), "אבגד הוזח\nטיכל");
        assert!(!v.wrap_width.is_finite());
        assert_eq!(v.max_rows, 0);
        // Rows and ellipsis apply to the logical text, so the "…" is at the visual left
        // end of the right-to-left line.
        st.max_rows = 1;
        st.ellipsis = true;
        let v = visual_style(&st, None, &mut mono);
        let d = displayed(&v);
        assert!(d.starts_with('…'), "{d}");
        assert!(d.chars().count() * 10 <= 95, "{d}");
        assert!(!v.ellipsis);
        // Words longer than a line break anywhere.
        let mut long = style("אבגדהוזחטי");
        long.wrap_width = 45.0;
        assert_eq!(visual(&long), "אבגד\nהוזח\nטי");
        // Explicit newlines start new paragraphs.
        assert_eq!(visual(&style("אב\nגד")), "אב\nגד");
        // A single row with an ellipsis is cut inside a word, not at the last space.
        let mut one = style("אבגד הוזחטיכלמנ");
        one.wrap_width = 125.0;
        one.max_rows = 1;
        one.ellipsis = true;
        let v = visual(&one);
        assert_eq!(v.chars().count(), 12, "{v}");
        assert!(v.ends_with('…'));
        // A single row that fits is left alone.
        one.wrap_width = 1000.0;
        assert_eq!(visual(&one), "אבגד הוזחטיכלמנ");
    }

    #[test]
    fn arabic_digits_keep_their_order() {
        // Arabic-Indic digits form a left-to-right run inside Arabic text.
        assert_eq!(shown("عدد ١٢٣"), format!("١٢٣ {}", rev("عدد")));
    }

    #[test]
    fn field_carets_follow_the_visual_line() {
        let mut m = mono;
        // Plain text: prefix widths.
        let plain = FieldLine::new("abc", UiTextDirection::Auto);
        assert!(!plain.is_bidi());
        assert_eq!(plain.caret_x(2, &mut m), 20.0);
        assert_eq!(plain.selection_spans(1, 3, &mut m), vec![(10.0, 30.0)]);
        assert_eq!(plain.caret_at(14.0, &mut m), 1);
        // Hebrew: logical caret 0 is at the right edge, the end at the left.
        let heb = FieldLine::new("אבג", UiTextDirection::Auto);
        assert!(heb.is_bidi());
        assert_eq!(heb.total_width(&mut m), 30.0);
        assert_eq!(heb.caret_x(0, &mut m), 30.0);
        assert_eq!(heb.caret_x(1, &mut m), 20.0);
        assert_eq!(heb.caret_x(3, &mut m), 0.0);
        assert_eq!(heb.caret_at(29.0, &mut m), 0);
        assert_eq!(heb.caret_at(1.0, &mut m), 3);
        assert_eq!(heb.selection_spans(0, 1, &mut m), vec![(20.0, 30.0)]);
        // Mixed LTR paragraph "ab אב": the Hebrew run sits right of "ab ".
        let mixed = FieldLine::new("ab אב", UiTextDirection::Auto);
        assert_eq!(mixed.caret_x(2, &mut m), 20.0);
        assert_eq!(
            mixed.caret_x(3, &mut m),
            50.0,
            "before the first Hebrew letter"
        );
        assert_eq!(mixed.caret_x(4, &mut m), 40.0);
        // A selection across the direction change covers two spans.
        assert_eq!(
            mixed.selection_spans(1, 4, &mut m),
            vec![(10.0, 30.0), (40.0, 50.0)]
        );
        // Every caret position is reachable by clicking it.
        for k in 0..=mixed.len() {
            let x = mixed.caret_x(k, &mut m);
            assert_eq!(mixed.caret_x(mixed.caret_at(x, &mut m), &mut m), x);
        }
    }
}
