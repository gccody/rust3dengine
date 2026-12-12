//! The in-editor documentation viewer (Help menu).
//!
//! Help used to hand the Markdown file to the desktop's "open" command;
//! when no application was registered for `.md` files (or the browser
//! opened on another workspace) the user saw a status message and nothing
//! else. The viewer shows the documentation inside the editor instead: a
//! window rendering the Markdown (headings, paragraphs, lists, code,
//! tables, links, images — see [`super::doc_images`]), with a section outline, back navigation between pages
//! and an "Open in browser" button. Pages come from the `docs/` folder
//! next to the editor when it exists (so edited docs show up), else from
//! the copy built into the editor, so Help always works.
//!
//! The tutorial teaches by example, so its code has to reach the script
//! editor intact: every text is selectable, each code block has a Copy
//! button, and a Spark block that is a whole script by itself has a "New
//! script" button that puts it in a new script and opens it (testers
//! retyped examples by hand and got them wrong). Many blocks are fragments
//! meant to go inside a function; those offer only Copy, since a script
//! that does not compile in `scripts/` stops the game from exporting. The
//! window closes when the script opens, so the new tab is in front.

use std::collections::HashMap;
use std::path::{Path, PathBuf};

use egui::{RichText, Ui};
use ember_runtime::core::assets::AssetSource;

use super::icons;
use super::state::{Tab, UiState};
use super::theme::PALETTE;
use super::widgets;
use crate::core::EditorCore;

/// Documentation built into the editor: (path under `docs/`, text).
const EMBEDDED: &[(&str, &str)] = &[
    (
        "getting-started.md",
        include_str!("../../../../docs/getting-started.md"),
    ),
    (
        "editor-reference.md",
        include_str!("../../../../docs/editor-reference.md"),
    ),
    (
        "scripting-api.md",
        include_str!("../../../../docs/scripting-api.md"),
    ),
    (
        "spark/spec.md",
        include_str!("../../../../docs/spark/spec.md"),
    ),
    (
        "spark/coming-from-lua.md",
        include_str!("../../../../docs/spark/coming-from-lua.md"),
    ),
    (
        "spark/aot.md",
        include_str!("../../../../docs/spark/aot.md"),
    ),
    (
        "editor-setup.md",
        include_str!("../../../../docs/editor-setup.md"),
    ),
    (
        "profiling.md",
        include_str!("../../../../docs/profiling.md"),
    ),
    ("rpc.md", include_str!("../../../../docs/rpc.md")),
    ("ui.md", include_str!("../../../../docs/ui.md")),
    ("sound.md", include_str!("../../../../docs/sound.md")),
    ("audio.md", include_str!("../../../../docs/audio.md")),
    (
        "navigation.md",
        include_str!("../../../../docs/navigation.md"),
    ),
    (
        "sequencer.md",
        include_str!("../../../../docs/sequencer.md"),
    ),
    ("movie.md", include_str!("../../../../docs/movie.md")),
    (
        "editor-plugins.md",
        include_str!("../../../../docs/editor-plugins.md"),
    ),
    ("shipping.md", include_str!("../../../../docs/shipping.md")),
    (
        "multiplayer.md",
        include_str!("../../../../docs/multiplayer.md"),
    ),
];

/// Where the online copy of the documentation lives.
const ONLINE: &str = "https://github.com/gccody/rust3dengine/blob/main/docs/";

/// Largest documentation file read from disk.
const MAX_DOC_BYTES: u64 = 4 * 1024 * 1024;

/// Help menu entries: (label, page).
pub const HELP_PAGES: &[(&str, &str)] = &[
    ("Getting Started tutorial", "getting-started.md"),
    ("Editor cheat sheet", "editor-reference.md"),
    ("Sound & Effects", "sound.md"),
    ("Scripting API reference", "scripting-api.md"),
    ("Spark language reference", "spark/spec.md"),
    ("Game UI guide", "ui.md"),
    ("Sequencer & cinematics", "sequencer.md"),
    ("Shipping your game", "shipping.md"),
    ("Online multiplayer", "multiplayer.md"),
    ("Editor plugins & tool scripts", "editor-plugins.md"),
    ("Editor automation (JSON-RPC)", "rpc.md"),
];

/// An inline piece of text.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Span {
    /// Plain text.
    Text(String),
    /// `**strong**`.
    Bold(String),
    /// `*emphasis*`.
    Italic(String),
    /// `` `code` ``.
    Code(String),
    /// `[text](target)`.
    Link {
        /// Shown text.
        text: String,
        /// Link target (page, `#anchor` or URL).
        target: String,
    },
    /// `![alt](src)`: a picture (path relative to the page).
    Image {
        /// Alternative text (shown while loading, on hover and when the
        /// picture cannot be shown).
        alt: String,
        /// Image path.
        src: String,
    },
}

/// A block of a page.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Block {
    /// `#` heading: level (1–6) and text.
    Heading(u8, String),
    /// A paragraph.
    Paragraph(Vec<Span>),
    /// A list item: nesting depth, number (ordered lists), text.
    Item(usize, Option<String>, Vec<Span>),
    /// A fenced code block.
    Code {
        /// The fence's language tag (`spark`, `sh`, …; empty when none).
        lang: String,
        /// The code, without the fence's own indentation.
        text: String,
    },
    /// A `>` quote.
    Quote(Vec<Span>),
    /// A table: rows of cells (the first row is the header).
    Table(Vec<Vec<String>>),
    /// `---`.
    Rule,
}

/// Where a page was loaded from.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DocSource {
    /// A file in a `docs/` folder.
    File(PathBuf),
    /// The copy built into the editor.
    Embedded,
}

/// What a link points at.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum LinkTarget {
    /// Another documentation page (path under `docs/`) and an optional
    /// section anchor.
    Page(String, Option<String>),
    /// A section of the current page.
    Anchor(String),
    /// A web address or anything else the desktop opens.
    External(String),
}

/// The open documentation window.
#[derive(Clone, Debug)]
pub struct DocViewer {
    /// Page path under `docs/`.
    pub page: String,
    /// Where the page came from.
    pub source: DocSource,
    /// Parsed page.
    pub blocks: Vec<Block>,
    /// Pages to go back to.
    pub history: Vec<String>,
    /// Heading (block index) to scroll to on the next frame.
    pub scroll_to: Option<usize>,
    /// The page was just opened: scroll to the top.
    pub reset_scroll: bool,
    /// Spark code blocks (by text) and whether each compiles as a script
    /// by itself (only those offer "New script"); filled as pages show.
    pub runnable: HashMap<String, bool>,
    /// A table row to mark (block index, row index): the API entry that
    /// Go to Definition opened.
    pub marked: Option<(usize, usize)>,
}

/// Files that mark a `docs/` folder as Ember's documentation. A `docs`
/// folder found above the editor could be anybody's (one in the home
/// folder, one at the file system root): only one holding Ember's own
/// references replaces the built-in pages.
const DOCS_MARKERS: &[&str] = &["spark/spec.md", "scripting-api.md"];

/// Is `dir` Ember's documentation folder?
pub fn is_ember_docs(dir: &Path) -> bool {
    DOCS_MARKERS.iter().all(|m| dir.join(m).is_file())
}

fn docs_dirs() -> Vec<PathBuf> {
    let mut dirs: Vec<PathBuf> = std::env::current_exe()
        .ok()
        .map(|exe| {
            exe.ancestors()
                .skip(1)
                .take(5)
                .map(|d| d.join("docs"))
                .filter(|d| is_ember_docs(d))
                .collect()
        })
        .unwrap_or_default();
    dirs.dedup();
    dirs
}

/// May a link leave the editor? Only web and mail addresses are handed to
/// the desktop's opener: other schemes (`file:`, custom URL handlers)
/// could start arbitrary programs.
pub fn allowed_external(url: &str) -> bool {
    let lower = url.trim().to_ascii_lowercase();
    ["http://", "https://", "mailto:"]
        .iter()
        .any(|p| lower.starts_with(p))
}

/// Normalises a page path (`docs/`-relative, no `..`, Markdown only).
pub fn page_path(page: &str) -> Result<String, String> {
    let p = ember_runtime::core::assets::normalize_path(page.trim_start_matches("./"))
        .map_err(|e| format!("{page}: {e}"))?;
    if !p.to_ascii_lowercase().ends_with(".md") {
        return Err(format!("{page} is not a documentation page"));
    }
    Ok(p)
}

/// Loads a page: from a `docs/` folder next to the editor, else the
/// built-in copy.
pub fn load(page: &str) -> Result<(String, DocSource), String> {
    let page = page_path(page)?;
    for dir in docs_dirs() {
        let file = dir.join(&page);
        if let Ok(meta) = std::fs::metadata(&file)
            && meta.is_file()
            && meta.len() <= MAX_DOC_BYTES
            && let Ok(text) = std::fs::read_to_string(&file)
        {
            return Ok((text, DocSource::File(file)));
        }
    }
    EMBEDDED
        .iter()
        .find(|(p, _)| *p == page)
        .map(|(_, t)| (t.to_string(), DocSource::Embedded))
        .ok_or_else(|| {
            format!(
                "The documentation page docs/{page} was not found next to the editor; it is online at {ONLINE}{page}"
            )
        })
}

impl DocViewer {
    /// Opens a page (`docs/`-relative path).
    pub fn open(page: &str) -> Result<Self, String> {
        let (text, source) = load(page)?;
        Ok(Self {
            page: page_path(page)?,
            source,
            blocks: parse(&text),
            history: Vec::new(),
            scroll_to: None,
            reset_scroll: true,
            runnable: HashMap::new(),
            marked: None,
        })
    }

    /// The page's title (its first heading, else the file name).
    pub fn title(&self) -> String {
        self.blocks
            .iter()
            .find_map(|b| match b {
                Block::Heading(_, t) => Some(t.clone()),
                _ => None,
            })
            .unwrap_or_else(|| self.page.clone())
    }

    /// Index of the heading with this anchor (`#section-name`).
    pub fn find_anchor(&self, anchor: &str) -> Option<usize> {
        let want = slug(anchor.trim_start_matches('#'));
        self.blocks
            .iter()
            .position(|b| matches!(b, Block::Heading(_, t) if slug(t) == want))
    }

    /// The table row documenting an API name as the type checker spells it
    /// (`audio.play`, `entity.look_at`, `array.push`): block and row
    /// index. The full name is preferred (`` `audio.play(`` ); methods and
    /// properties are listed by their own name.
    pub fn find_api(&self, name: &str) -> Option<(usize, usize)> {
        let short = name.rsplit('.').next().unwrap_or(name);
        let mut wanted = vec![format!("`{name}("), format!("`{name}`")];
        if short != name {
            wanted.extend([
                format!("`{short}("),
                format!("`{short}`"),
                format!(".{short}("),
            ]);
        }
        for want in &wanted {
            for (b, block) in self.blocks.iter().enumerate() {
                if let Block::Table(rows) = block
                    && let Some(r) = rows
                        .iter()
                        .skip(1)
                        .position(|row| row.first().is_some_and(|c| c.contains(want.as_str())))
                {
                    return Some((b, r + 1));
                }
            }
        }
        None
    }

    /// Scrolls to a table row and marks it.
    pub fn highlight(&mut self, (block, row): (usize, usize)) {
        self.marked = Some((block, row));
        self.scroll_to = Some(block);
        self.reset_scroll = false;
    }

    /// Follows a link; returns an error message for pages that cannot be
    /// shown (external targets are returned for the desktop to open).
    pub fn follow(&mut self, target: &str) -> Result<Option<String>, String> {
        match resolve_link(&self.page, target) {
            LinkTarget::Anchor(a) => {
                self.scroll_to = self.find_anchor(&a);
                Ok(None)
            }
            LinkTarget::Page(page, anchor) => {
                let mut next = DocViewer::open(&page)?;
                next.history = std::mem::take(&mut self.history);
                next.history.push(self.page.clone());
                if let Some(a) = anchor {
                    next.scroll_to = next.find_anchor(&a);
                }
                *self = next;
                Ok(None)
            }
            LinkTarget::External(url) if allowed_external(&url) => Ok(Some(url)),
            LinkTarget::External(url) => Err(format!(
                "{url}: only web (http, https) and mail links are opened"
            )),
        }
    }

    /// Goes back to the previous page.
    pub fn back(&mut self) -> Result<(), String> {
        let Some(prev) = self.history.pop() else {
            return Ok(());
        };
        let mut next = DocViewer::open(&prev)?;
        next.history = std::mem::take(&mut self.history);
        *self = next;
        Ok(())
    }

    /// The documentation folder the page was read from (`None` for the
    /// copy built into the editor): pictures are read relative to it.
    pub fn docs_root(&self) -> Option<PathBuf> {
        match &self.source {
            DocSource::File(file) => file
                .ancestors()
                .nth(self.page.split('/').count())
                .map(Path::to_path_buf),
            DocSource::Embedded => None,
        }
    }

    /// Where "Open in browser" goes: the file, or the online page.
    pub fn external_target(&self) -> String {
        match &self.source {
            DocSource::File(p) => p.display().to_string(),
            DocSource::Embedded => format!("{ONLINE}{}", self.page),
        }
    }
}

/// Opens a page in the viewer (reporting in the status bar): in the
/// Documentation panel when docked (the default, so the page never covers
/// the scene view), else in its window.
pub fn open(ui: &mut UiState, page: &str) {
    match DocViewer::open(page) {
        Ok(v) => {
            let title = v.title();
            ui.doc_viewer = Some(v);
            if ui.prefs.docs_docked {
                ui.status(format!("Opened {title} in the Documentation panel"));
                ui.focus_tab(Tab::Docs);
            } else {
                ui.status(format!("Opened {title} in the documentation window"));
                ui.focus.scope = None;
            }
        }
        Err(e) => ui.error(e),
    }
}

/// GitHub-style heading anchor: lower case, spaces to dashes, other
/// punctuation dropped.
pub fn slug(text: &str) -> String {
    text.trim()
        .to_lowercase()
        .chars()
        .filter_map(|c| {
            if c.is_alphanumeric() || c == '-' || c == '_' {
                Some(c)
            } else if c == ' ' {
                Some('-')
            } else {
                None
            }
        })
        .collect()
}

/// Resolves a link found on page `current`.
pub fn resolve_link(current: &str, target: &str) -> LinkTarget {
    let target = target.trim();
    if let Some(anchor) = target.strip_prefix('#') {
        return LinkTarget::Anchor(anchor.to_string());
    }
    if target.contains("://") || target.starts_with("mailto:") {
        return LinkTarget::External(target.to_string());
    }
    let (path, anchor) = match target.split_once('#') {
        Some((p, a)) => (p, Some(a.to_string())),
        None => (target, None),
    };
    // Relative to the current page's folder.
    let base = current.rsplit_once('/').map_or("", |(d, _)| d);
    let joined = if base.is_empty() {
        path.to_string()
    } else {
        format!("{base}/{path}")
    };
    // Collapse `..` within docs/ (a link may climb out of a subfolder).
    let mut parts: Vec<&str> = Vec::new();
    for part in joined.split('/') {
        match part {
            "" | "." => {}
            ".." => {
                if parts.pop().is_none() {
                    return LinkTarget::External(format!("{ONLINE}{path}"));
                }
            }
            p => parts.push(p),
        }
    }
    let resolved = parts.join("/");
    if resolved.to_ascii_lowercase().ends_with(".md") {
        LinkTarget::Page(resolved, anchor)
    } else {
        // Source files and folders: the repository online.
        LinkTarget::External(format!("{ONLINE}{resolved}"))
    }
}

/// Parses the inline formatting of a line of text.
pub fn parse_inline(text: &str) -> Vec<Span> {
    let mut out: Vec<Span> = Vec::new();
    let mut plain = String::new();
    let chars: Vec<char> = text.chars().collect();
    let flush = |plain: &mut String, out: &mut Vec<Span>| {
        if !plain.is_empty() {
            out.push(Span::Text(std::mem::take(plain)));
        }
    };
    // Where each delimiter next starts, from every position (built once,
    // back to front): looking a closer up is then constant time, so a line
    // full of unmatched `[` or backticks stays linear instead of scanning
    // to the end of the line from each of them.
    let next_of = |pat: &[char]| -> Vec<Option<usize>> {
        let mut next = vec![None; chars.len() + 1];
        for j in (0..chars.len()).rev() {
            next[j] = if chars[j..].starts_with(pat) {
                Some(j)
            } else {
                next[j + 1]
            };
        }
        next
    };
    let (tick, star2, star, link_mid, paren) = (
        next_of(&['`']),
        next_of(&['*', '*']),
        next_of(&['*']),
        next_of(&[']', '(']),
        next_of(&[')']),
    );
    let at = |table: &[Option<usize>], from: usize| table.get(from).copied().flatten();
    let mut i = 0;
    while i < chars.len() {
        let c = chars[i];
        if c == '\\' && i + 1 < chars.len() && "\\`*_[]()#!".contains(chars[i + 1]) {
            plain.push(chars[i + 1]);
            i += 2;
            continue;
        }
        if c == '`'
            && let Some(end) = at(&tick, i + 1)
        {
            flush(&mut plain, &mut out);
            out.push(Span::Code(chars[i + 1..end].iter().collect()));
            i = end + 1;
            continue;
        }
        if c == '*'
            && chars.get(i + 1) == Some(&'*')
            && let Some(end) = at(&star2, i + 2)
            && end > i + 2
        {
            flush(&mut plain, &mut out);
            let inner: String = chars[i + 2..end].iter().collect();
            out.extend(styled(&inner, true));
            i = end + 2;
            continue;
        }
        if c == '*'
            && chars.get(i + 1).is_some_and(|n| !n.is_whitespace())
            && let Some(end) = at(&star, i + 1)
            && end > i + 1
        {
            flush(&mut plain, &mut out);
            let inner: String = chars[i + 1..end].iter().collect();
            out.extend(styled(&inner, false));
            i = end + 1;
            continue;
        }
        if c == '!'
            && chars.get(i + 1) == Some(&'[')
            && let Some(close) = at(&link_mid, i + 2)
            && let Some(end) = at(&paren, close + 2)
        {
            flush(&mut plain, &mut out);
            out.push(Span::Image {
                alt: chars[i + 2..close].iter().collect(),
                src: chars[close + 2..end].iter().collect(),
            });
            i = end + 1;
            continue;
        }
        if c == '['
            && let Some(close) = at(&link_mid, i + 1)
            && let Some(end) = at(&paren, close + 2)
        {
            flush(&mut plain, &mut out);
            // `[**Create**](…)` shows "Create", not the stars.
            let text: String = chars[i + 1..close].iter().collect();
            out.push(Span::Link {
                text: plain_text(&parse_inline(&text)),
                target: chars[close + 2..end].iter().collect(),
            });
            i = end + 1;
            continue;
        }
        plain.push(c);
        i += 1;
    }
    flush(&mut plain, &mut out);
    out
}

/// The spans of bold (`bold`) or italic text: its links and code keep
/// their own look (a bold `**[Your first obby](#your-first-obby)**` is a
/// link, not the raw Markdown), the rest takes the emphasis.
fn styled(inner: &str, bold: bool) -> Vec<Span> {
    parse_inline(inner)
        .into_iter()
        .map(|s| match s {
            Span::Text(t) | Span::Bold(t) | Span::Italic(t) if bold => Span::Bold(t),
            Span::Text(t) | Span::Bold(t) | Span::Italic(t) => Span::Italic(t),
            other => other,
        })
        .collect()
}

fn list_marker(line: &str) -> Option<(usize, Option<String>, &str)> {
    let indent = line.len() - line.trim_start().len();
    let t = line.trim_start();
    for m in ["* ", "- ", "+ "] {
        if let Some(rest) = t.strip_prefix(m) {
            return Some((indent / 2, None, rest));
        }
    }
    let digits: String = t.chars().take_while(|c| c.is_ascii_digit()).collect();
    if !digits.is_empty()
        && digits.len() <= 4
        && let Some(rest) = t[digits.len()..].strip_prefix(". ")
    {
        return Some((indent / 2, Some(digits), rest));
    }
    None
}

fn table_cells(line: &str) -> Vec<String> {
    let t = line.trim().trim_start_matches('|').trim_end_matches('|');
    t.split('|').map(|c| c.trim().replace('`', "")).collect()
}

/// Parses a Markdown page into blocks (the subset the documentation uses).
pub fn parse(md: &str) -> Vec<Block> {
    let mut out = Vec::new();
    let mut para: Vec<String> = Vec::new();
    // Current list item: (depth, number, text).
    let mut item: Option<(usize, Option<String>, String)> = None;
    let mut quote: Vec<String> = Vec::new();
    let mut table: Vec<Vec<String>> = Vec::new();
    // Open fence: language, its indentation (removed from the code lines,
    // so code in a list item copies without the list's indentation), code.
    let mut code: Option<(String, usize, String)> = None;
    fn flush(
        out: &mut Vec<Block>,
        para: &mut Vec<String>,
        item: &mut Option<(usize, Option<String>, String)>,
        quote: &mut Vec<String>,
        table: &mut Vec<Vec<String>>,
    ) {
        if !para.is_empty() {
            out.push(Block::Paragraph(parse_inline(&para.join(" "))));
            para.clear();
        }
        if let Some((d, n, t)) = item.take() {
            out.push(Block::Item(d, n, parse_inline(&t)));
        }
        if !quote.is_empty() {
            out.push(Block::Quote(parse_inline(&quote.join(" "))));
            quote.clear();
        }
        if !table.is_empty() {
            out.push(Block::Table(std::mem::take(table)));
        }
    }
    for line in md.lines() {
        if let Some((lang, indent, buf)) = &mut code {
            if line.trim_start().starts_with("```") {
                out.push(Block::Code {
                    lang: std::mem::take(lang),
                    text: buf.trim_end().to_string(),
                });
                code = None;
            } else {
                let strip = line.chars().take(*indent).take_while(|c| *c == ' ').count();
                buf.push_str(&line[strip..]);
                buf.push('\n');
            }
            continue;
        }
        let t = line.trim();
        if let Some(info) = t.strip_prefix("```") {
            flush(&mut out, &mut para, &mut item, &mut quote, &mut table);
            let lang = info.split_whitespace().next().unwrap_or("").to_lowercase();
            let indent = line.len() - line.trim_start_matches(' ').len();
            code = Some((lang, indent, String::new()));
            continue;
        }
        if t.is_empty() {
            flush(&mut out, &mut para, &mut item, &mut quote, &mut table);
            continue;
        }
        let hashes = t.chars().take_while(|c| *c == '#').count();
        if (1..=6).contains(&hashes) && t[hashes..].starts_with(' ') {
            flush(&mut out, &mut para, &mut item, &mut quote, &mut table);
            out.push(Block::Heading(hashes as u8, t[hashes..].trim().to_string()));
            continue;
        }
        if t.len() >= 3 && (t.chars().all(|c| c == '-') || t.chars().all(|c| c == '*')) {
            flush(&mut out, &mut para, &mut item, &mut quote, &mut table);
            out.push(Block::Rule);
            continue;
        }
        if t.starts_with('|') {
            if table.is_empty() {
                flush(&mut out, &mut para, &mut item, &mut quote, &mut table);
            }
            let cells = table_cells(t);
            let separator = cells
                .iter()
                .all(|c| !c.is_empty() && c.chars().all(|ch| ch == '-' || ch == ':'));
            if !separator {
                table.push(cells);
            }
            continue;
        }
        if let Some(rest) = t.strip_prefix('>') {
            if quote.is_empty() {
                flush(&mut out, &mut para, &mut item, &mut quote, &mut table);
            }
            quote.push(rest.trim().to_string());
            continue;
        }
        if let Some((depth, num, rest)) = list_marker(line) {
            flush(&mut out, &mut para, &mut item, &mut quote, &mut table);
            item = Some((depth, num, rest.trim().to_string()));
            continue;
        }
        if let Some((_, _, text)) = &mut item {
            // A continuation line of the item.
            text.push(' ');
            text.push_str(t);
            continue;
        }
        para.push(t.to_string());
    }
    if let Some((lang, _, buf)) = code {
        out.push(Block::Code {
            lang,
            text: buf.trim_end().to_string(),
        });
    }
    flush(&mut out, &mut para, &mut item, &mut quote, &mut table);
    out
}

fn plain_text(spans: &[Span]) -> String {
    spans
        .iter()
        .map(|s| match s {
            Span::Text(t) | Span::Bold(t) | Span::Italic(t) | Span::Code(t) => t.as_str(),
            Span::Link { text, .. } => text.as_str(),
            Span::Image { alt, .. } => alt.as_str(),
        })
        .collect()
}

/// What drawing a page's pictures needs: the page, its documentation
/// folder and the picture cache.
struct Pictures<'a> {
    page: &'a str,
    root: Option<&'a Path>,
    images: &'a mut super::doc_images::DocImages,
}

impl Pictures<'_> {
    fn show(&mut self, u: &mut Ui, alt: &str, src: &str) {
        let file = super::doc_images::image_file(self.root, self.page, src);
        super::doc_images::image_ui(u, self.images, file, alt);
    }
}

/// Draws inline spans; returns the target of a clicked link.
fn spans_ui(u: &mut Ui, spans: &[Span], pics: &mut Pictures<'_>) -> Option<String> {
    let mut clicked = None;
    // A paragraph that is only a picture is drawn as a block.
    if let [Span::Image { alt, src }] = spans {
        pics.show(u, alt, src);
        return None;
    }
    u.horizontal_wrapped(|u| {
        u.spacing_mut().item_spacing.x = 0.0;
        for s in spans {
            match s {
                Span::Text(t) => {
                    u.label(t);
                }
                Span::Bold(t) => {
                    u.label(RichText::new(t).strong());
                }
                Span::Italic(t) => {
                    u.label(RichText::new(t).italics());
                }
                Span::Code(t) => {
                    u.label(
                        RichText::new(t)
                            .monospace()
                            .color(PALETTE.accent)
                            .background_color(PALETTE.bg_deep),
                    );
                }
                Span::Link { text, target } => {
                    if u.link(text).on_hover_text(target).clicked() {
                        clicked = Some(target.clone());
                    }
                }
                Span::Image { alt, src } => pics.show(u, alt, src),
            }
        }
    });
    clicked
}

/// What a click in a page asks for.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PageAction {
    /// Follow a link.
    Follow(String),
    /// Copy a code block.
    Copy(String),
    /// Make a new script from a code block.
    NewScript(String),
}

/// Is a code block's language Spark (offered as a new script)?
pub fn is_spark(lang: &str) -> bool {
    matches!(lang, "spark" | "spk")
}

/// The first free `scripts/snippet[_N].spk` for code taken from the
/// documentation (`exists` tells whether a path is taken).
pub fn snippet_path(exists: impl Fn(&str) -> bool) -> Option<String> {
    (1..1000)
        .map(|n| {
            if n == 1 {
                "scripts/snippet.spk".to_string()
            } else {
                format!("scripts/snippet_{n}.spk")
            }
        })
        .find(|p| !exists(p))
}

/// The script a documentation code block becomes.
fn script_source(code: &str) -> String {
    let mut source = code.trim_end().to_string();
    source.push('\n');
    source
}

/// Does `code` compile as a script on its own (so "New script" can offer
/// it without leaving a broken script that blocks exporting)?
pub fn compiles_alone(core: &EditorCore, code: &str) -> bool {
    core.check_script_source("scripts/snippet.spk", &script_source(code))
        .is_empty()
}

/// Creates a script holding `code` (a documentation code block that
/// compiles, see [`compiles_alone`]; anything else is refused, never
/// written) and opens it, closing the documentation window so the new tab
/// is in front.
pub fn new_script(core: &mut EditorCore, ui: &mut UiState, code: &str) {
    let Some(path) = snippet_path(|p| core.assets.exists(p)) else {
        ui.error("Too many snippet scripts in scripts/; rename or delete some");
        return;
    };
    let r = core.write_script(&path, &script_source(code), false);
    if ui
        .report(r, |_| {
            format!("Created {path} from the documentation (Help opens the page again)")
        })
        .is_some()
    {
        ui.doc_viewer = None;
        super::assets::refresh(core, ui, true);
        super::external_editor::open_script(core, ui, &path, None);
    }
}

/// The note above a page when the keymap in use (another preset, or
/// remapped keys) differs from the Ember keys the guides name, listing
/// the user's own keys: "Your keys differ from the guides': Command
/// Palette Ctrl+Shift+P (guide: Ctrl+K) · …".
pub fn keys_note(ctx: &egui::Context) -> Option<String> {
    let map = super::keymap::current(ctx);
    let diffs = super::keymap::guide_key_differences(ctx, &map);
    if diffs.is_empty() {
        return None;
    }
    let list = diffs
        .iter()
        .map(|(cmd, mine, guide)| {
            format!(
                "{} {mine} (guide: {guide})",
                cmd.label().trim_end_matches('…')
            )
        })
        .collect::<Vec<_>>()
        .join(" · ");
    Some(format!(
        "{}  The guides name the Ember preset's keys; yours differ: {list}",
        icons::KEYBOARD
    ))
}

/// What the reader asked for while a page was drawn.
#[derive(Debug, Default)]
struct Outcome {
    follow: Option<String>,
    copied: Option<String>,
    new_script: Option<String>,
    back: bool,
    browser_error: Option<String>,
    /// Dock the viewer as a panel (`Some(true)`) or float it (`Some(false)`).
    dock: Option<bool>,
}

/// Compiles the page's Spark blocks once each to know which are whole
/// scripts (only those offer "New script").
fn check_runnable(core: &EditorCore, viewer: &mut DocViewer) {
    for block in &viewer.blocks {
        if let Block::Code { lang, text } = block
            && is_spark(lang)
            && !viewer.runnable.contains_key(text)
        {
            let ok = compiles_alone(core, text);
            viewer.runnable.insert(text.clone(), ok);
        }
    }
}

/// The viewer's toolbar and page (shared by the window and the panel).
fn viewer_ui(
    u: &mut Ui,
    viewer: &mut DocViewer,
    images: &mut super::doc_images::DocImages,
    docked: bool,
) -> Outcome {
    let mut out = Outcome::default();
    u.horizontal_wrapped(|u| {
        if u.add_enabled(
            !viewer.history.is_empty(),
            egui::Button::new(icons::ARROW_LEFT),
        )
        .on_hover_text("Back")
        .clicked()
        {
            out.back = true;
        }
        u.label(RichText::new(viewer.title()).strong());
        // A panel is narrow: where the page is shows on Copy path.
        if !docked {
            u.label(
                RichText::new(&viewer.page)
                    .small()
                    .color(PALETTE.text_faint),
            );
        }
    });
    if let Some(note) = keys_note(u.ctx()) {
        u.label(RichText::new(note).small().color(PALETTE.warning));
    }
    u.horizontal_wrapped(|u| {
        let headings: Vec<(usize, u8, String)> = viewer
            .blocks
            .iter()
            .enumerate()
            .filter_map(|(i, b)| match b {
                Block::Heading(l, t) if *l <= 3 => Some((i, *l, t.clone())),
                _ => None,
            })
            .collect();
        egui::ComboBox::from_id_salt("doc_outline")
            .selected_text(format!("{}  Sections", icons::LIST))
            .truncate()
            .height(400.0)
            .show_ui(u, |u| {
                for (i, level, text) in &headings {
                    let indent = "    ".repeat(usize::from(level.saturating_sub(1)));
                    if u.selectable_label(false, format!("{indent}{text}"))
                        .clicked()
                    {
                        viewer.scroll_to = Some(*i);
                    }
                }
            });
        let (icon, label, tip) = if docked {
            (
                icons::ARROW_SQUARE_OUT,
                "Float",
                "Show the documentation in a floating window",
            )
        } else {
            (
                icons::SQUARES_FOUR,
                "Dock",
                "Show the documentation as a panel beside the scene view (remembered)",
            )
        };
        if u.button(format!("{icon}  {label}"))
            .on_hover_text(tip)
            .clicked()
        {
            out.dock = Some(!docked);
        }
        let target = viewer.external_target();
        if u.button(format!("{}  Open in browser", icons::ARROW_SQUARE_OUT))
            .on_hover_text(&target)
            .clicked()
            && let Err(e) = super::commands::open_external(&target)
        {
            // No browser: the path goes to the clipboard and the
            // message says where the page is.
            u.ctx().copy_text(target.clone());
            out.browser_error = Some(format!("{e}. The address was copied: {target}"));
        }
        if u.button(format!("{}  Copy path", icons::COPY))
            .on_hover_text(&target)
            .clicked()
        {
            u.ctx().copy_text(target.clone());
        }
        if !docked {
            let from = match &viewer.source {
                DocSource::File(p) => p.display().to_string(),
                DocSource::Embedded => "built into the editor".to_string(),
            };
            u.label(RichText::new(from).small().color(PALETTE.text_faint));
        }
    });
    u.separator();
    let mut scroll = egui::ScrollArea::vertical()
        .id_salt(("doc_scroll", viewer.page.as_str()))
        .auto_shrink([false, false]);
    if viewer.reset_scroll {
        scroll = scroll.vertical_scroll_offset(0.0);
        viewer.reset_scroll = false;
    }
    let scroll_to = viewer.scroll_to.take();
    scroll.show(u, |u| {
        u.set_max_width(u.available_width().min(820.0));
        // Documentation is read to be copied from (the editor's
        // own panels keep labels unselectable).
        u.style_mut().interaction.selectable_labels = true;
        let root = viewer.docs_root();
        let mut pics = Pictures {
            page: &viewer.page,
            root: root.as_deref(),
            images,
        };
        for (i, block) in viewer.blocks.iter().enumerate() {
            let marked = viewer.marked.filter(|m| m.0 == i).map(|m| m.1);
            match block_ui(
                u,
                block,
                scroll_to == Some(i),
                marked,
                &viewer.runnable,
                &mut pics,
            ) {
                Some(PageAction::Follow(t)) => out.follow = Some(t),
                Some(PageAction::Copy(code)) => out.copied = Some(code),
                Some(PageAction::NewScript(code)) => out.new_script = Some(code),
                None => {}
            }
        }
    });
    out
}

/// Acts on what the reader asked for; returns the code of a "New script"
/// button that was pressed.
fn apply(
    ctx: &egui::Context,
    ui: &mut UiState,
    viewer: &mut DocViewer,
    out: Outcome,
) -> Option<String> {
    if let Some(e) = out.browser_error {
        ui.error(e);
    }
    if let Some(code) = out.copied {
        let lines = code.lines().count();
        ctx.copy_text(code);
        ui.status(format!(
            "Copied {lines} line{} of code",
            if lines == 1 { "" } else { "s" }
        ));
    }
    if out.back
        && let Err(e) = viewer.back()
    {
        ui.error(e);
    }
    if let Some(target) = out.follow {
        match viewer.follow(&target) {
            Ok(Some(url)) => {
                if let Err(e) = super::commands::open_external(&url) {
                    ui.error(e);
                }
            }
            Ok(None) => {}
            Err(e) => ui.error(e),
        }
    }
    if let Some(dock) = out.dock {
        set_docked(ui, dock);
    }
    out.new_script
}

/// Reopens the page that was open when the editor closed (`page` from the
/// project session): a Documentation panel restored with the layout shows
/// it again instead of coming back empty. Nothing happens without a page,
/// for a page that no longer exists, or when the viewer is docked but the
/// layout has no Documentation panel.
pub fn restore(ui: &mut UiState, page: Option<&str>) {
    let Some(page) = page else {
        return;
    };
    if ui.prefs.docs_docked && !ui.has_tab(&Tab::Docs) {
        return;
    }
    match DocViewer::open(page) {
        Ok(v) => ui.doc_viewer = Some(v),
        Err(e) => log::info!("documentation page {page} not reopened: {e}"),
    }
}

/// Shows the documentation as a dock panel (`true`, remembered in the
/// preferences) or in a floating window.
pub fn set_docked(ui: &mut UiState, docked: bool) {
    if ui.prefs.docs_docked != docked {
        ui.prefs.docs_docked = docked;
        ui.prefs_dirty = true;
    }
    if docked {
        ui.open_tab(Tab::Docs);
    } else {
        // Deferred: the panel may be the one asking, while the dock draws.
        ui.tab_close_requests.push(Tab::Docs);
    }
}

/// Draws the floating documentation window, when the viewer is not docked.
/// Returns the code of a "New script" button that was pressed (the caller
/// makes the script).
pub fn show(ctx: &egui::Context, core: &EditorCore, ui: &mut UiState) -> Option<String> {
    if ui.prefs.docs_docked {
        // Docked: the panel draws it. A page opened while no panel is
        // there opens one; closing the panel closes the page.
        if ui.doc_viewer.is_some() && !ui.has_tab(&Tab::Docs) && !ui.tab_requested(&Tab::Docs) {
            ui.doc_viewer = None;
        }
        return None;
    }
    let mut viewer = ui.doc_viewer.take()?;
    check_runnable(core, &mut viewer);
    let mut open = true;
    let screen = ctx.content_rect();
    let mut out = Outcome::default();
    egui::Window::new(format!("{}  Documentation", icons::BOOK_OPEN))
        .id(egui::Id::unique("doc_viewer"))
        .open(&mut open)
        .default_size(egui::vec2(
            (screen.width() * 0.6).clamp(360.0, 860.0),
            (screen.height() * 0.75).clamp(300.0, 900.0),
        ))
        .default_pos(screen.center() - egui::vec2(screen.width() * 0.3, screen.height() * 0.37))
        .collapsible(false)
        .resizable(true)
        .show(ctx, |u| {
            out = viewer_ui(u, &mut viewer, &mut ui.doc_images, false);
        });
    let code = apply(ctx, ui, &mut viewer, out);
    if open {
        ui.doc_viewer = Some(viewer);
    }
    code
}

/// The Documentation panel (the viewer docked): the open page, or the
/// Help pages to choose from.
pub fn panel(u: &mut Ui, core: &mut EditorCore, ui: &mut UiState) {
    let Some(mut viewer) = ui.doc_viewer.take() else {
        u.add_space(8.0);
        u.label(RichText::new("Documentation").strong());
        u.add_space(4.0);
        for &(label, page) in HELP_PAGES {
            if u.link(format!("{}  {label}", icons::BOOK_OPEN)).clicked() {
                open(ui, page);
            }
        }
        return;
    };
    check_runnable(core, &mut viewer);
    let out = egui::Frame::new()
        .inner_margin(egui::Margin::symmetric(6, 4))
        .show(u, |u| viewer_ui(u, &mut viewer, &mut ui.doc_images, true))
        .inner;
    let ctx = u.ctx().clone();
    let code = apply(&ctx, ui, &mut viewer, out);
    // Floated: the window takes the page over.
    ui.doc_viewer = Some(viewer);
    if let Some(code) = code {
        new_script(core, ui, &code);
    }
}

fn block_ui(
    u: &mut Ui,
    block: &Block,
    scroll_here: bool,
    marked_row: Option<usize>,
    runnable: &HashMap<String, bool>,
    pics: &mut Pictures<'_>,
) -> Option<PageAction> {
    match block {
        Block::Heading(level, text) => {
            u.add_space(if *level <= 2 { 10.0 } else { 6.0 });
            let size = match level {
                1 => 24.0,
                2 => 19.0,
                3 => 16.0,
                _ => 14.0,
            };
            let text = plain_text(&parse_inline(text));
            let r = u.label(RichText::new(text).size(size).strong().color(PALETTE.text));
            if scroll_here {
                r.scroll_to_me(Some(egui::Align::TOP));
            }
            if *level <= 2 {
                u.separator();
            }
            None
        }
        Block::Paragraph(spans) => {
            let r = spans_ui(u, spans, pics);
            u.add_space(6.0);
            r.map(PageAction::Follow)
        }
        Block::Item(depth, number, spans) => {
            let mut r = None;
            u.horizontal(|u| {
                u.add_space(12.0 + 16.0 * *depth as f32);
                let bullet = number.as_ref().map_or("•".to_string(), |n| format!("{n}."));
                u.label(RichText::new(bullet).color(PALETTE.text_dim));
                u.vertical(|u| r = spans_ui(u, spans, pics));
            });
            r.map(PageAction::Follow)
        }
        Block::Code { lang, text } => {
            let mut action = None;
            egui::Frame::new()
                .fill(PALETTE.bg_deep)
                .corner_radius(4)
                .inner_margin(egui::Margin::same(8))
                .show(u, |u| {
                    u.set_width(u.available_width());
                    u.horizontal(|u| {
                        if !lang.is_empty() {
                            u.add(
                                egui::Label::new(
                                    RichText::new(lang).small().color(PALETTE.text_faint),
                                )
                                .selectable(false),
                            );
                        }
                        u.with_layout(egui::Layout::right_to_left(egui::Align::Center), |u| {
                            if widgets::icon_text_button(u, icons::COPY, "Copy")
                                .on_hover_text("Copy this code to the clipboard")
                                .clicked()
                            {
                                action = Some(PageAction::Copy(text.clone()));
                            }
                            if is_spark(lang)
                                && runnable.get(text) == Some(&true)
                                && widgets::icon_text_button(u, icons::FILE_PLUS, "New script")
                                    .on_hover_text(
                                        "Create a script in scripts/ holding this code and open it",
                                    )
                                    .clicked()
                            {
                                action = Some(PageAction::NewScript(text.clone()));
                            }
                        });
                    });
                    u.add(egui::Label::new(RichText::new(text).monospace().size(12.5)).wrap());
                });
            u.add_space(6.0);
            action
        }
        Block::Quote(spans) => {
            let mut r = None;
            egui::Frame::new()
                .stroke(egui::Stroke::new(1.0, PALETTE.border))
                .inner_margin(egui::Margin::symmetric(10, 4))
                .show(u, |u| r = spans_ui(u, spans, pics));
            u.add_space(6.0);
            r.map(PageAction::Follow)
        }
        Block::Table(rows) => {
            let cols = rows.iter().map(Vec::len).max().unwrap_or(0);
            let width = u.available_width();
            let mut followed = None;
            egui::Grid::new(u.next_auto_id())
                .striped(true)
                .num_columns(cols)
                .spacing([14.0, 4.0])
                .max_col_width((width / cols.max(1) as f32).max(80.0))
                .show(u, |u| {
                    for (r, row) in rows.iter().enumerate() {
                        let marked = marked_row == Some(r);
                        for (c, cell) in row.iter().enumerate() {
                            let spans = parse_inline(cell);
                            // Cells with links draw them as links.
                            if r > 0
                                && !marked
                                && spans.iter().any(|s| matches!(s, Span::Link { .. }))
                            {
                                let cell_w = (width / cols.max(1) as f32).max(80.0);
                                u.scope(|u| {
                                    u.set_max_width(cell_w);
                                    if let Some(t) = spans_ui(u, &spans, pics) {
                                        followed = Some(t);
                                    }
                                });
                                continue;
                            }
                            let text = plain_text(&spans);
                            let t = if r == 0 {
                                RichText::new(text).strong()
                            } else if marked {
                                RichText::new(text).strong().color(PALETTE.accent)
                            } else {
                                RichText::new(text)
                            };
                            let resp = u.add(egui::Label::new(t).wrap());
                            if marked && c == 0 && scroll_here {
                                resp.scroll_to_me(Some(egui::Align::Center));
                            }
                        }
                        u.end_row();
                    }
                });
            u.add_space(6.0);
            followed.map(PageAction::Follow)
        }
        Block::Rule => {
            u.separator();
            None
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A Documentation panel restored with the layout after a restart shows
    /// the page it had, not the empty page list.
    #[test]
    fn a_restored_docs_panel_gets_its_page_back() {
        let mut ui = UiState::default();
        ui.prefs.docs_docked = true;
        // No panel in the layout: nothing to show it in.
        restore(&mut ui, Some("editor-reference.md"));
        assert!(ui.doc_viewer.is_none());
        let first = ui.dock.iter_all_tabs().next().map(|(p, _)| p).unwrap();
        ui.dock[first.surface].push_to_first_leaf(Tab::Docs);
        restore(&mut ui, Some("editor-reference.md"));
        assert_eq!(
            ui.doc_viewer.as_ref().map(|v| v.page.as_str()),
            Some("editor-reference.md")
        );
        // A page that went away (or a hostile path) is skipped.
        ui.doc_viewer = None;
        restore(&mut ui, Some("../../etc/passwd"));
        restore(&mut ui, Some("no-such-page.md"));
        assert!(ui.doc_viewer.is_none());
    }

    #[test]
    fn inline_formatting() {
        assert_eq!(
            parse_inline("Press **Play** (or `Ctrl+P`), see [the API](scripting-api.md) *now*"),
            vec![
                Span::Text("Press ".into()),
                Span::Bold("Play".into()),
                Span::Text(" (or ".into()),
                Span::Code("Ctrl+P".into()),
                Span::Text("), see ".into()),
                Span::Link {
                    text: "the API".into(),
                    target: "scripting-api.md".into()
                },
                Span::Text(" ".into()),
                Span::Italic("now".into()),
            ]
        );
        // Unclosed markers and lone stars stay text.
        assert_eq!(
            parse_inline("a * b `c"),
            vec![Span::Text("a * b `c".into())]
        );
        assert_eq!(parse_inline(r"\*not\*"), vec![Span::Text("*not*".into())]);
        assert_eq!(parse_inline(""), Vec::<Span>::new());
        assert_eq!(parse_inline("[x]"), vec![Span::Text("[x]".into())]);
    }

    #[test]
    fn blocks() {
        let md = "# Title\n\nSome *text*\ncontinues.\n\n* one\n  more\n  * nested\n1. first\n\n```sh\nls -la\n\n# not a heading\n```\n> quoted\n\n| A | B |\n|---|:-:|\n| `x` | y |\n\n---\n";
        let b = parse(md);
        assert_eq!(b[0], Block::Heading(1, "Title".into()));
        assert_eq!(
            b[1],
            Block::Paragraph(vec![
                Span::Text("Some ".into()),
                Span::Italic("text".into()),
                Span::Text(" continues.".into())
            ])
        );
        assert_eq!(
            b[2],
            Block::Item(0, None, vec![Span::Text("one more".into())])
        );
        assert_eq!(
            b[3],
            Block::Item(1, None, vec![Span::Text("nested".into())])
        );
        assert_eq!(
            b[4],
            Block::Item(0, Some("1".into()), vec![Span::Text("first".into())])
        );
        assert_eq!(
            b[5],
            Block::Code {
                lang: "sh".into(),
                text: "ls -la\n\n# not a heading".into()
            }
        );
        assert_eq!(b[6], Block::Quote(vec![Span::Text("quoted".into())]));
        assert_eq!(
            b[7],
            Block::Table(vec![
                vec!["A".to_string(), "B".to_string()],
                vec!["x".to_string(), "y".to_string()]
            ])
        );
        assert_eq!(b[8], Block::Rule);
        assert_eq!(b.len(), 9);
        // An unterminated fence keeps its code.
        assert_eq!(
            parse("```\ncode"),
            vec![Block::Code {
                lang: String::new(),
                text: "code".into()
            }]
        );
        // Code in a list item loses the item's indentation, not its own.
        assert_eq!(
            parse("1. Type:\n   ```Spark\n   fn f() {\n       x()\n   }\n   ```"),
            vec![
                Block::Item(0, Some("1".into()), vec![Span::Text("Type:".into())]),
                Block::Code {
                    lang: "spark".into(),
                    text: "fn f() {\n    x()\n}".into()
                }
            ]
        );
    }

    #[test]
    fn links_resolve_between_pages() {
        assert_eq!(
            resolve_link("getting-started.md", "spark/coming-from-lua.md"),
            LinkTarget::Page("spark/coming-from-lua.md".into(), None)
        );
        assert_eq!(
            resolve_link("spark/spec.md", "../ui.md#text"),
            LinkTarget::Page("ui.md".into(), Some("text".into()))
        );
        assert_eq!(
            resolve_link("ui.md", "#layout"),
            LinkTarget::Anchor("layout".into())
        );
        assert_eq!(
            resolve_link("ui.md", "https://example.com/x"),
            LinkTarget::External("https://example.com/x".into())
        );
        assert!(matches!(
            resolve_link("ui.md", "../crates/x.rs"),
            LinkTarget::External(_)
        ));
        assert!(matches!(
            resolve_link("ui.md", "../../etc/passwd.md"),
            LinkTarget::External(_)
        ));
        assert_eq!(slug("2. Find your way around"), "2-find-your-way-around");
    }

    #[test]
    fn only_web_and_mail_links_leave_the_editor() {
        assert!(allowed_external("https://example.com"));
        assert!(allowed_external("HTTP://example.com"));
        assert!(allowed_external("mailto:a@b.c"));
        for bad in [
            "file:///etc/passwd",
            "ssh://host",
            "steam://run/1",
            "vscode://x",
        ] {
            assert!(!allowed_external(bad), "{bad}");
        }
        let mut v = DocViewer::open("getting-started.md").unwrap();
        assert!(v.follow("file:///etc/passwd").is_err());
        assert!(v.follow("custom-app://do/something").is_err());
        assert_eq!(
            v.follow("https://example.com/x").unwrap(),
            Some("https://example.com/x".to_string())
        );
    }

    #[test]
    fn a_foreign_docs_folder_is_not_ours() {
        let dir = tempfile::tempdir().unwrap();
        let docs = dir.path().join("docs");
        std::fs::create_dir_all(docs.join("spark")).unwrap();
        std::fs::write(docs.join("getting-started.md"), "# Someone else's").unwrap();
        assert!(!is_ember_docs(&docs));
        std::fs::write(docs.join("spark/spec.md"), "#").unwrap();
        std::fs::write(docs.join("scripting-api.md"), "#").unwrap();
        assert!(is_ember_docs(&docs));
        // The repository's own folder qualifies.
        let repo = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../docs");
        assert!(is_ember_docs(&repo));
    }

    #[test]
    fn unmatched_delimiters_parse_in_linear_time() {
        // Quadratic scanning would take seconds on these lines.
        for c in ["[", "`", "*", "**", "[a]("] {
            let line = c.repeat(200_000);
            let t = std::time::Instant::now();
            let spans = parse_inline(&line);
            assert!(!spans.is_empty());
            assert!(t.elapsed().as_secs() < 5, "{c}: {:?}", t.elapsed());
        }
        // Matched delimiters still work around unmatched ones.
        assert_eq!(
            parse_inline("[ `a` ["),
            vec![
                Span::Text("[ ".into()),
                Span::Code("a".into()),
                Span::Text(" [".into())
            ]
        );
    }

    #[test]
    fn every_help_page_opens_and_links_work() {
        for (_, page) in HELP_PAGES {
            let v = DocViewer::open(page).unwrap();
            assert!(!v.blocks.is_empty(), "{page}");
            assert!(!v.title().is_empty());
        }
        let mut v = DocViewer::open("getting-started.md").unwrap();
        assert!(v.title().starts_with("Getting started"));
        assert!(v.find_anchor("#11-save-and-share").is_some());
        assert!(v.find_anchor("#use-your-own-character").is_some());
        // The Sound & Effects chapter links back into the tutorial and the references.
        let mut s = DocViewer::open("sound.md").unwrap();
        assert!(s.title().starts_with("Sound"));
        for link in [
            "getting-started.md",
            "audio.md",
            "scripting-api.md#particles",
        ] {
            assert!(s.follow(link).is_ok(), "{link}");
            s.back().unwrap();
        }
        assert_eq!(v.follow("spark/coming-from-lua.md"), Ok(None));
        assert_eq!(v.page, "spark/coming-from-lua.md");
        assert_eq!(v.history, vec!["getting-started.md".to_string()]);
        v.back().unwrap();
        assert_eq!(v.page, "getting-started.md");
        assert!(v.history.is_empty());
        assert_eq!(
            v.follow("https://example.com"),
            Ok(Some("https://example.com".into()))
        );
        assert!(v.follow("missing-page.md").is_err());
        assert_eq!(v.page, "getting-started.md", "a failed link keeps the page");
        assert!(DocViewer::open("../secrets.md").is_err());
        assert!(DocViewer::open("getting-started.txt").is_err());
    }

    #[test]
    fn the_tutorial_and_the_cheat_sheet_link_to_sections_that_exist() {
        for page in ["getting-started.md", "editor-reference.md"] {
            let v = DocViewer::open(page).unwrap();
            let mut links = Vec::new();
            for block in &v.blocks {
                if let Block::Paragraph(spans) | Block::Item(_, _, spans) | Block::Quote(spans) =
                    block
                {
                    for span in spans {
                        if let Span::Link { target, .. } = span {
                            links.push(target.clone());
                        }
                    }
                }
            }
            assert!(!links.is_empty(), "{page} has links");
            for link in links {
                if link.starts_with("http") {
                    continue;
                }
                let (target, anchor) = match link.split_once('#') {
                    Some((t, a)) => (t, Some(a)),
                    None => (link.as_str(), None),
                };
                let dest = if target.is_empty() {
                    v.clone()
                } else {
                    let mut w = v.clone();
                    assert!(w.follow(target).is_ok(), "{page}: {link}");
                    w
                };
                if let Some(a) = anchor {
                    assert!(
                        dest.find_anchor(a).is_some(),
                        "{page}: {link} names a section that does not exist"
                    );
                }
            }
        }
    }

    /// Text a page shows as plain words (code and code blocks excluded).
    fn shown_words(blocks: &[Block]) -> Vec<String> {
        let words = |spans: Vec<Span>| -> Vec<String> {
            spans
                .into_iter()
                .filter_map(|s| match s {
                    Span::Text(t) | Span::Bold(t) | Span::Italic(t) => Some(t),
                    Span::Link { text, .. } => Some(text),
                    _ => None,
                })
                .collect()
        };
        let mut out = Vec::new();
        for b in blocks {
            match b {
                Block::Paragraph(spans) | Block::Item(_, _, spans) | Block::Quote(spans) => {
                    out.extend(words(spans.clone()));
                }
                Block::Heading(_, text) => out.extend(words(parse_inline(text))),
                Block::Table(rows) => {
                    for cell in rows.iter().flatten() {
                        out.extend(words(parse_inline(cell)));
                    }
                }
                Block::Code { .. } | Block::Rule => {}
            }
        }
        out
    }

    #[test]
    fn links_inside_bold_and_italic_are_links() {
        assert_eq!(
            parse_inline("**[Your first obby](#your-first-obby)** (15 minutes)"),
            vec![
                Span::Link {
                    text: "Your first obby".into(),
                    target: "#your-first-obby".into()
                },
                Span::Text(" (15 minutes)".into()),
            ]
        );
        assert_eq!(
            parse_inline("*see [the API](scripting-api.md) and `x`*"),
            vec![
                Span::Italic("see ".into()),
                Span::Link {
                    text: "the API".into(),
                    target: "scripting-api.md".into()
                },
                Span::Italic(" and ".into()),
                Span::Code("x".into()),
            ]
        );
        assert_eq!(
            parse_inline("[**Create**](a.md)"),
            vec![Span::Link {
                text: "Create".into(),
                target: "a.md".into()
            }]
        );
    }

    /// No page of the built-in documentation shows raw Markdown link
    /// syntax: every `[text](target)` becomes a link wherever it is (bold,
    /// italics, tables, headings).
    #[test]
    fn no_embedded_page_shows_raw_link_markdown() {
        for (page, md) in EMBEDDED {
            for word in shown_words(&parse(md)) {
                assert!(
                    !word.contains("]("),
                    "{page} shows raw link Markdown: {word:?}"
                );
            }
        }
    }

    /// Anchor links in the built-in pages lead to sections that exist.
    #[test]
    fn every_embedded_anchor_link_finds_its_section() {
        for (page, md) in EMBEDDED {
            let mut links = Vec::new();
            for b in parse(md) {
                let spans = match b {
                    Block::Paragraph(s) | Block::Item(_, _, s) | Block::Quote(s) => s,
                    Block::Table(rows) => rows
                        .iter()
                        .flatten()
                        .flat_map(|c| parse_inline(c))
                        .collect(),
                    _ => continue,
                };
                for s in spans {
                    if let Span::Link { target, .. } = s
                        && let Some(anchor) = target.strip_prefix('#')
                    {
                        links.push(anchor.to_string());
                    }
                }
            }
            let v = DocViewer::open(page).unwrap();
            for a in links {
                assert!(
                    v.find_anchor(&a).is_some(),
                    "{page}: #{a} names a section that does not exist"
                );
            }
        }
    }

    #[test]
    fn help_opens_a_visible_window() {
        let mut ui = UiState::default();
        // The floating window (the panel is the default; see laptop_tests).
        ui.prefs.docs_docked = false;
        open(&mut ui, "getting-started.md");
        assert!(ui.doc_viewer.is_some());
        let (msg, err, _) = ui.status.clone().unwrap();
        assert!(!err && msg.contains("Getting started"), "{msg}");
        let h = crate::gui::harness::Harness::new();
        let ctx = egui::Context::default();
        for _ in 0..2 {
            let raw = egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    egui::vec2(1366.0, 768.0),
                )),
                ..Default::default()
            };
            let mut out = ctx.run_ui(raw, |root| {
                show(root.ctx(), &h.core, &mut ui);
            });
            out.textures_delta.clear();
        }
        assert!(ui.doc_viewer.is_some(), "stays open");
        let shown = ctx.memory(|m| {
            m.areas().visible_last_frame(&egui::LayerId::new(
                egui::Order::Middle,
                egui::Id::unique("doc_viewer"),
            ))
        });
        assert!(shown, "the window is on screen");
        let mut ui2 = UiState::default();
        open(&mut ui2, "no-such-page.md");
        assert!(ui2.doc_viewer.is_none());
        assert!(ui2.status.unwrap().1, "an error explains it");
    }

    const SAMPLE: &str = "# Coins\n\nPick them up with this script.\n\n```spark\nfn on_start() {\n    print(\"hi\")\n}\n```\n\n```sh\ncargo run\n```\n\nInside `on_update`:\n\n```spark\nif input.key_pressed(\"R\") {\n    world.reload()\n}\n```\n";

    /// The whole editor with the documentation window showing `SAMPLE`.
    fn harness_with_sample() -> crate::gui::harness::Harness {
        let mut h = crate::gui::harness::Harness::new();
        open(&mut h.ui, "getting-started.md");
        if let Some(v) = &mut h.ui.doc_viewer {
            v.blocks = parse(SAMPLE);
        }
        h.idle();
        h.idle();
        h
    }

    #[test]
    fn images_parse_and_draw_from_the_docs_folder() {
        assert_eq!(
            parse_inline("See ![the gizmo](img/gizmo.png) here, not [a link](x.md)!"),
            vec![
                Span::Text("See ".into()),
                Span::Image {
                    alt: "the gizmo".into(),
                    src: "img/gizmo.png".into()
                },
                Span::Text(" here, not ".into()),
                Span::Link {
                    text: "a link".into(),
                    target: "x.md".into()
                },
                Span::Text("!".into()),
            ]
        );
        assert_eq!(parse_inline("Wow!"), vec![Span::Text("Wow!".into())]);
        // A page from a docs folder on disk draws its picture.
        let dir = tempfile::tempdir().unwrap();
        let docs = dir.path().join("docs");
        std::fs::create_dir_all(docs.join("spark/img")).unwrap();
        image::RgbaImage::from_pixel(12, 8, image::Rgba([1, 2, 3, 255]))
            .save(docs.join("spark/img/shot.png"))
            .unwrap();
        let page = docs.join("spark/guide.md");
        let mut h = crate::gui::harness::Harness::new();
        open(&mut h.ui, "getting-started.md");
        if let Some(v) = &mut h.ui.doc_viewer {
            v.page = "spark/guide.md".into();
            v.source = DocSource::File(page);
            v.blocks = parse(
                "# Guide\n\n![A screenshot](img/shot.png)\n\nText with ![missing](nope.png) inline.\n",
            );
            assert_eq!(v.docs_root(), Some(docs.clone()));
        }
        // The Documentation panel opens on the first frame, draws on the next.
        h.idle();
        h.idle();
        assert_eq!(h.ui.doc_images.loading(), 1, "read off the UI thread");
        let ctx = h.ctx.clone();
        h.ui.doc_images.wait_one(&ctx);
        h.idle();
        assert_eq!(h.ui.doc_images.loading(), 0, "the picture arrived");
        assert!(
            h.find_containing("nope.png was not found").is_some(),
            "the reason is shown"
        );
        // The built-in copy has no folder for pictures.
        let v = DocViewer::open("getting-started.md").unwrap();
        if v.source == DocSource::Embedded {
            assert_eq!(v.docs_root(), None);
        }
    }

    #[test]
    fn code_blocks_copy_with_one_click() {
        let mut h = harness_with_sample();
        let copies: Vec<_> = h.texts_containing("Copy");
        assert_eq!(
            copies.iter().filter(|t| t.ends_with("Copy")).count(),
            3,
            "one Copy button per code block: {copies:?}"
        );
        let first = h
            .find(&format!("{}  Copy", icons::COPY))
            .expect("Copy button");
        h.click(first.center());
        assert_eq!(h.clipboard, "fn on_start() {\n    print(\"hi\")\n}");
        assert!(
            h.ui.status
                .as_ref()
                .is_some_and(|s| s.0.contains("3 lines")),
            "{:?}",
            h.ui.status
        );
        // Only Spark blocks that are whole scripts offer a new script
        // (not the shell block, not the fragment).
        assert_eq!(h.texts_containing("New script").len(), 1);
    }

    #[test]
    fn a_spark_block_becomes_a_new_script() {
        let mut h = harness_with_sample();
        let button = h.find_containing("New script").expect("button");
        h.click(button.center());
        h.idle();
        let path = "scripts/snippet.spk";
        assert_eq!(
            h.core.assets.read_string(path).unwrap(),
            "fn on_start() {\n    print(\"hi\")\n}\n"
        );
        assert!(
            h.ui.dock.find_tab(&Tab::Script(path.into())).is_some(),
            "opened in the script editor"
        );
        // The window is out of the way: the new script is in front.
        assert!(h.ui.doc_viewer.is_none());
        h.idle();
        h.idle();
        assert!(
            h.texts_containing("on_start")
                .iter()
                .any(|t| t.contains("print")),
            "the script is drawn: {:?}",
            h.texts_containing("on_start")
        );
        // A second one does not overwrite the first.
        open(&mut h.ui, "getting-started.md");
        if let Some(v) = &mut h.ui.doc_viewer {
            v.blocks = parse(SAMPLE);
        }
        h.idle();
        let button = h.find_containing("New script").expect("button");
        h.click(button.center());
        assert!(h.core.assets.exists("scripts/snippet_2.spk"));
        assert!(h.core.assets.exists(path));
        // Export still finds every script compiling.
        assert!(h.core.check_all_scripts().is_empty());
    }

    #[test]
    fn fragments_are_never_written_as_scripts() {
        let mut h = crate::gui::harness::Harness::new();
        let fragment = "if input.key_pressed(\"R\") {\n    world.reload()\n}";
        assert!(!compiles_alone(&h.core, fragment));
        assert!(compiles_alone(
            &h.core,
            "fn on_start() {\n    print(\"hi\")\n}"
        ));
        // Even if asked directly, nothing broken lands in scripts/.
        new_script(&mut h.core, &mut h.ui, fragment);
        assert!(!h.core.assets.exists("scripts/snippet.spk"));
        assert!(
            h.ui.status.as_ref().is_some_and(|s| s.1),
            "{:?}",
            h.ui.status
        );
        assert!(h.core.check_all_scripts().is_empty());
        // Of the shipped documentation's Spark blocks, those offered as new
        // scripts all compile, and the tutorial's fragments are not offered.
        let md = load("getting-started.md").unwrap().0;
        let blocks: Vec<String> = parse(&md)
            .into_iter()
            .filter_map(|b| match b {
                Block::Code { lang, text } if is_spark(&lang) => Some(text),
                _ => None,
            })
            .collect();
        let offered = blocks.iter().filter(|t| compiles_alone(&h.core, t)).count();
        assert!(
            offered > 0 && offered < blocks.len(),
            "{offered} of {}",
            blocks.len()
        );
        assert!(
            blocks
                .iter()
                .filter(|t| t.trim_start().starts_with("if input.key_pressed"))
                .all(|t| !compiles_alone(&h.core, t))
        );
    }

    #[test]
    fn page_text_can_be_selected_and_copied() {
        let mut h = harness_with_sample();
        let para = h.find_containing("Pick them up").expect("paragraph drawn");
        let from = egui::pos2(para.min.x + 1.0, para.center().y);
        let to = egui::pos2(para.max.x - 1.0, para.center().y);
        h.hover(from);
        h.press_at(from, egui::PointerButton::Primary);
        h.hover(egui::pos2(from.x + 20.0, from.y));
        h.hover(to);
        h.release_at(to, egui::PointerButton::Primary);
        h.key(egui::Key::C, egui::Modifiers::COMMAND);
        assert!(
            h.clipboard.contains("Pick them up"),
            "selected text copied: {:?}",
            h.clipboard
        );
    }

    #[test]
    fn the_page_names_the_users_own_keys_when_the_preset_differs() {
        let mut h = harness_with_sample();
        assert!(
            h.find_containing("yours differ").is_none(),
            "no note with the Ember keys"
        );
        h.ui.prefs.keymap.preset = crate::gui::keymap::KeymapPreset::Godot;
        h.idle();
        h.idle();
        let note = h
            .texts_containing("yours differ")
            .into_iter()
            .next()
            .expect("the note is drawn");
        assert!(
            note.contains("Command Palette Ctrl+Shift+P (guide: Ctrl+K)"),
            "{note}"
        );
        assert!(note.contains("Save All Ctrl+Alt+Shift+S"), "{note}");
        assert!(!note.contains("Undo"), "same keys are not listed: {note}");
    }

    #[test]
    fn snippet_names_count_up() {
        assert_eq!(
            snippet_path(|_| false).as_deref(),
            Some("scripts/snippet.spk")
        );
        assert_eq!(
            snippet_path(|p| p == "scripts/snippet.spk").as_deref(),
            Some("scripts/snippet_2.spk")
        );
        assert_eq!(snippet_path(|_| true), None);
        assert!(is_spark("spark") && is_spark("spk") && !is_spark("sh") && !is_spark(""));
    }
}
