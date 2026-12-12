//! The Search panel: "find in files" over every project script (Ctrl+Shift+F),
//! "replace in files" (Ctrl+Shift+H, see [`super::replace_files`]) and the
//! results of "find usages" of an asset.
//!
//! Both are lists of places to jump to, so they share one dockable panel.
//! Searches run on demand (Enter, option toggles, re-run button) rather than
//! on every keystroke, and see unsaved editor text. Clicking a result opens
//! the file at the match: scripts in the code editor with the match
//! selected, scenes and prefabs the way the asset browser opens them, other
//! files revealed in the Assets panel.

use std::collections::BTreeMap;

use egui::{RichText, Ui};

use super::assets;
use super::find::FindRequest;
use super::icons;
use super::replace_files::{self, ReplaceState};
use super::state::{Tab, UiState};
use super::theme::PALETTE;
use super::widgets;
use crate::core::{AssetUsage, EditorCore, ScriptMatch, SearchOptions, UsageKind};

/// Matches shown by the panel at most.
pub const PANEL_LIMIT: usize = 2000;

/// What the panel shows.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum SearchMode {
    /// Find in files.
    #[default]
    Text,
    /// Usages of an asset.
    Usages,
}

/// State of the Search panel.
#[derive(Debug, Default)]
pub struct SearchPanelState {
    /// Text mode or usages mode.
    pub mode: SearchMode,
    /// Find-in-files query.
    pub query: String,
    /// Matching options.
    pub options: SearchOptions,
    /// Results of the last search.
    pub results: Vec<ScriptMatch>,
    /// More matches exist than are listed.
    pub truncated: bool,
    /// The query and options the results belong to.
    pub searched: Option<(String, SearchOptions)>,
    /// Error of the last search.
    pub error: Option<String>,
    /// Focus the query field on the next frame.
    pub focus: bool,
    /// The asset whose usages are listed, and the usages.
    pub usages: Option<(String, Vec<AssetUsage>)>,
    /// The script symbol whose references are listed (Find All
    /// References); shown in the Usages tab instead of an asset's usages.
    pub references: Option<SymbolRefs>,
    /// Replace in files.
    pub replace: ReplaceState,
    /// Signal connections of the open document and the prefabs whose
    /// signal or function matches the query (scenes and prefabs name
    /// script functions too).
    pub connections: Vec<crate::core::connections::ConnectionRow>,
    /// The script files' version and the unsaved text the results were
    /// found in: when either moves on (a rename, a replace, an edit), the
    /// search runs again, as VS Code's search view does.
    pub stamp: Option<(u64, u64)>,
}

/// The references of a script symbol, as the Usages tab lists them.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SymbolRefs {
    /// The symbol's name.
    pub name: String,
    /// Its signature or type.
    pub detail: String,
    /// What it is (`function`, `field`).
    pub kind: String,
    /// Where the search started (script, byte offset), to search again.
    pub origin: (String, usize),
    /// The references, the declaration included.
    pub refs: Vec<crate::core::Reference>,
}

/// Unsaved text of open script documents (searches see what users see).
pub fn unsaved_scripts(ui: &UiState) -> BTreeMap<String, String> {
    ui.scripts
        .iter()
        .filter(|(_, d)| d.dirty())
        .map(|(p, d)| (p.clone(), d.text.clone()))
        .collect()
}

/// A fingerprint of the unsaved script text a search sees.
fn unsaved_fingerprint(overrides: &BTreeMap<String, String>) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut h = std::collections::hash_map::DefaultHasher::new();
    overrides.hash(&mut h);
    h.finish()
}

/// What the results of a search depend on, as it stands now.
fn current_stamp(core: &EditorCore, ui: &UiState) -> (u64, u64) {
    (
        core.scripts_version(),
        unsaved_fingerprint(&unsaved_scripts(ui)),
    )
}

/// Runs the last find-in-files search again when the scripts changed
/// since (a file renamed or deleted, a replace, an edit in the code
/// editor), so the list never points at text that moved. The query being
/// typed is left alone. Returns true when it ran.
pub fn refresh_if_stale(core: &EditorCore, ui: &mut UiState) -> bool {
    let Some((query, options)) = ui.search.searched.clone() else {
        return false;
    };
    if ui.search.stamp == Some(current_stamp(core, ui)) {
        return false;
    }
    let typed = std::mem::replace(&mut ui.search.query, query);
    let typed_options = std::mem::replace(&mut ui.search.options, options);
    let mode = ui.search.mode.clone();
    run_search(core, ui);
    ui.search.mode = mode;
    ui.search.query = typed;
    ui.search.options = typed_options;
    true
}

/// Runs the find-in-files search for the panel's query.
pub fn run_search(core: &EditorCore, ui: &mut UiState) {
    let overrides = unsaved_scripts(ui);
    let stamp = (core.scripts_version(), unsaved_fingerprint(&overrides));
    let st = &mut ui.search;
    st.stamp = Some(stamp);
    st.mode = SearchMode::Text;
    st.connections.clear();
    if st.query.is_empty() {
        st.results.clear();
        st.truncated = false;
        st.searched = None;
        st.error = None;
        return;
    }
    match core.find_in_scripts(&st.query, st.options, &overrides, PANEL_LIMIT) {
        Ok((results, truncated)) => {
            st.results = results;
            st.truncated = truncated;
            st.error = None;
        }
        Err(e) => {
            st.results.clear();
            st.truncated = false;
            st.error = Some(e.to_string());
        }
    }
    if st.error.is_none() {
        let (q, o) = (st.query.clone(), st.options);
        st.connections = core
            .all_connections()
            .into_iter()
            .filter(|r| {
                !crate::core::find_matches(&r.signal, &q, o).is_empty()
                    || !crate::core::find_matches(&r.function, &q, o).is_empty()
            })
            .collect();
    }
    st.searched = Some((st.query.clone(), st.options));
}

/// Opens the panel for a find-in-files search, pre-filled with the selected
/// text of the active script when there is one.
pub fn open_find_in_files(ctx: &egui::Context, core: &EditorCore, ui: &mut UiState) {
    if let Some(path) = active_script(ui)
        && let Some(doc) = ui.scripts.get(&path)
        && let Some(r) = egui::TextEdit::load_state(ctx, super::script_editor::editor_id(&path))
            .and_then(|s| s.cursor.char_range())
    {
        let (a, b) = (
            r.primary.index.0.min(r.secondary.index.0),
            r.primary.index.0.max(r.secondary.index.0),
        );
        let sel: String = doc.text.chars().skip(a).take(b - a).collect();
        if !sel.is_empty() && !sel.contains('\n') {
            ui.search.query = sel;
            run_search(core, ui);
        }
    }
    ui.search.mode = SearchMode::Text;
    ui.search.focus = true;
    ui.focus_tab(Tab::Search);
}

/// Lists the usages of `path` in the panel.
pub fn show_usages(core: &mut EditorCore, ui: &mut UiState, path: &str) {
    match core.asset_usages(path) {
        Ok(list) => {
            let n = list.len();
            ui.search.usages = Some((path.to_string(), list));
            ui.search.references = None;
            ui.search.mode = SearchMode::Usages;
            ui.focus_tab(Tab::Search);
            ui.status(match n {
                0 => format!("{path} is not used anywhere"),
                1 => format!("{path} is used in 1 place"),
                n => format!("{path} is used in {n} places"),
            });
        }
        Err(e) => ui.error(e.to_string()),
    }
}

/// The script shown in the focused dock leaf, if any.
pub fn active_script(ui: &mut UiState) -> Option<String> {
    match ui.dock.find_active_focused() {
        Some((_, Tab::Script(p))) => Some(p.clone()),
        _ => None,
    }
}

/// Opens the find (or find & replace) bar of the active script.
pub fn request_find(ui: &mut UiState, request: FindRequest) {
    match active_script(ui).and_then(|p| ui.scripts.get_mut(&p)) {
        Some(doc) => doc.find_request = Some(request),
        None => ui.status("Open a script to search in it (Find in Files in the command palette searches every script)"),
    }
}

/// Opens a find-in-files match: the script at the match, selected.
pub fn open_match(core: &mut EditorCore, ui: &mut UiState, m: &ScriptMatch) {
    super::script_editor::open_at(core, ui, &m.path, Some((m.line, m.col)));
    if let Some(doc) = ui.scripts.get_mut(&m.path) {
        let start = super::script_editor::offset_of(&doc.text, m.line, m.col);
        let end = doc.text[start..]
            .char_indices()
            .nth(m.len)
            .map_or(doc.text.len(), |(i, _)| start + i);
        doc.select = Some((start, end));
    }
}

/// Opens a usage: scripts at the line, scenes and prefabs as the asset
/// browser opens them, anything else revealed in the Assets panel.
pub fn open_usage(core: &mut EditorCore, ui: &mut UiState, u: &AssetUsage) {
    match u.kind {
        UsageKind::Script => {
            super::script_editor::open_at(core, ui, &u.file, Some((u.line, u.col)))
        }
        UsageKind::Scene if u.file == core.scene_path => {
            ui.status(format!("{} is the open scene", u.file));
        }
        UsageKind::Scene | UsageKind::Prefab => assets::open_asset(core, ui, &u.file),
        UsageKind::Material | UsageKind::Other => assets::reveal(ui, &u.file),
    }
}

/// Groups results by file, keeping their order.
pub fn by_file<T>(items: &[T], file: impl Fn(&T) -> &str) -> Vec<(&str, Vec<&T>)> {
    let mut out: Vec<(&str, Vec<&T>)> = Vec::new();
    for it in items {
        let f = file(it);
        match out.last_mut() {
            Some((last, list)) if *last == f => list.push(it),
            _ => out.push((f, vec![it])),
        }
    }
    out
}

/// Draws the Search panel.
pub fn show(u: &mut Ui, core: &mut EditorCore, ui: &mut UiState) {
    u.horizontal(|u| {
        let text = ui.search.mode == SearchMode::Text;
        if u.selectable_label(text, format!("{}  Find in files", icons::MAGNIFYING_GLASS))
            .clicked()
        {
            ui.search.mode = SearchMode::Text;
        }
        let label = match (&ui.search.references, &ui.search.usages) {
            (Some(r), _) => format!("{}  References to {}", icons::LINK, r.name),
            (None, Some((p, _))) => format!("{}  Usages of {}", icons::LINK, file_name(p)),
            (None, None) => format!("{}  Usages", icons::LINK),
        };
        // Always clickable: without results it explains how to get some.
        if u.add(egui::Button::selectable(!text, label))
            .on_hover_text(
                "Right-click an asset → Find usages, or a name in a script → Find All References (Shift+F12)",
            )
            .clicked()
        {
            ui.search.mode = SearchMode::Usages;
        }
    });
    u.separator();
    match ui.search.mode {
        SearchMode::Text => text_view(u, core, ui),
        SearchMode::Usages => usages_view(u, core, ui),
    }
}

fn file_name(path: &str) -> &str {
    path.rsplit('/').next().unwrap_or(path)
}

fn text_view(u: &mut Ui, core: &mut EditorCore, ui: &mut UiState) {
    refresh_if_stale(core, ui);
    let mut run = false;
    u.horizontal(|u| {
        replace_files::toggle_button(u, ui);
        let st = &mut ui.search;
        let r = u.add(
            egui::TextEdit::singleline(&mut st.query)
                .hint_text("Find in every script (Enter)")
                .desired_width((u.available_width() - 120.0).clamp(120.0, 420.0)),
        );
        if std::mem::take(&mut st.focus) {
            r.request_focus();
        }
        if r.lost_focus() && u.input(|i| i.key_pressed(egui::Key::Enter)) {
            run = true;
            r.request_focus();
        }
        let mut toggle = |u: &mut Ui, on: &mut bool, text: RichText, tip: &str| {
            if u.add(
                egui::Button::new(text)
                    .selected(*on)
                    .frame_when_inactive(false),
            )
            .on_hover_text(tip)
            .clicked()
            {
                *on = !*on;
                run = true;
            }
        };
        toggle(
            u,
            &mut st.options.case_sensitive,
            RichText::new(icons::TEXT_AA),
            "Match case",
        );
        toggle(
            u,
            &mut st.options.whole_word,
            RichText::new("ab").underline().monospace(),
            "Match whole word",
        );
        if widgets::icon_button(u, icons::ARROW_CLOCKWISE, "Search again").clicked() {
            run = true;
        }
    });
    if run {
        run_search(core, ui);
    }
    let replacing = replace_files::previewing(ui);
    if replacing && replace_files::replace_row(u, ui) {
        replace_files::apply(core, ui);
    }
    let st = &ui.search;
    if let Some(e) = &st.error {
        u.label(RichText::new(e).color(PALETTE.error));
        return;
    }
    let Some((q, _)) = &st.searched else {
        widgets::empty_state(
            u,
            icons::MAGNIFYING_GLASS,
            "Find in files",
            "Type text and press Enter to search every script of the project.",
        );
        return;
    };
    let files = by_file(&st.results, |m| m.path.as_str());
    let summary = match st.results.len() {
        0 if !st.connections.is_empty() => format!(
            "No script matches; {} signal connection{}",
            st.connections.len(),
            if st.connections.len() == 1 { "" } else { "s" }
        ),
        0 => format!("No results for \u{201C}{q}\u{201D}"),
        n => format!(
            "{n}{} match{} in {} file{}",
            if st.truncated { "+" } else { "" },
            if n == 1 { "" } else { "es" },
            files.len(),
            if files.len() == 1 { "" } else { "s" }
        ),
    };
    u.label(RichText::new(summary).small().color(PALETTE.text_faint));
    let mut open: Option<ScriptMatch> = None;
    let mut open_connection: Option<crate::core::connections::ConnectionRow> = None;
    let mut toggled: Option<String> = None;
    let replacement = replacing.then_some(st.replace.text.as_str());
    egui::ScrollArea::vertical()
        .id_salt("search_results")
        .auto_shrink([false, false])
        .show(u, |u| {
            for (file, matches) in &files {
                let id = u.make_persistent_id(("search_file", *file));
                let kept = !replacing || replace_files::included(ui, file);
                egui::collapsing_header::CollapsingState::load_with_default_open(u.ctx(), id, true)
                    .show_header(u, |u| {
                        if replacing && replace_files::file_checkbox(u, ui, file) {
                            toggled = Some(file.to_string());
                        }
                        u.label(
                            RichText::new(format!(
                                "{}  {file}  ({})",
                                icons::FILE_CODE,
                                matches.len()
                            ))
                            .color(if kept {
                                PALETTE.text
                            } else {
                                PALETTE.text_faint
                            }),
                        );
                    })
                    .body(|u| {
                        for m in matches {
                            if result_row(
                                u,
                                &format!("{}:{}", m.line, m.col),
                                &m.text,
                                m.text_col,
                                m.len,
                                replacement.filter(|_| kept),
                            )
                            .clicked()
                            {
                                open = Some((*m).clone());
                            }
                        }
                    });
            }
            if !st.connections.is_empty() {
                egui::CollapsingHeader::new(
                    RichText::new(format!(
                        "{}  Signal connections in scenes and prefabs  ({})",
                        icons::LINK,
                        st.connections.len()
                    ))
                    .color(PALETTE.text),
                )
                .id_salt("search_connections")
                .default_open(true)
                .show(u, |u| {
                    if replacing {
                        u.label(
                            RichText::new(
                                "Replace does not change connections: rename the function or signal (F2) to update them with the scripts.",
                            )
                            .small()
                            .color(PALETTE.text_faint),
                        );
                    }
                    for r in &st.connections {
                        let text = format!(
                            "{}.{} → {}.{}()",
                            r.emitter_path, r.signal, r.target_path, r.function
                        );
                        let col = text.find(&q.to_string()).map_or(0, |b| text[..b].chars().count());
                        let loc = r.document.rsplit('/').next().unwrap_or(&r.document).to_string();
                        if result_row(u, &loc, &text, col, q.chars().count(), None).clicked() {
                            open_connection = Some(r.clone());
                        }
                    }
                });
            }
        });
    if let Some(r) = open_connection {
        let site = crate::core::connections::DocumentSite {
            document: r.document.clone(),
            open: r.open,
            entity: r.emitter,
            entity_path: r.emitter_path.clone(),
            what: format!(
                "{}.{} → {}.{}()",
                r.emitter_path, r.signal, r.target_path, r.function
            ),
        };
        open_site(core, ui, &site);
    }
    if let Some(f) = toggled {
        replace_files::toggle_file(ui, &f);
    }
    if let Some(m) = open {
        open_match(core, ui, &m);
    }
}

/// A clickable result row: location, then the line with the match
/// highlighted; with a `replacement` (replace preview) the match is struck
/// out and the replacement follows it. Returns the row's response.
fn result_row(
    u: &mut Ui,
    location: &str,
    text: &str,
    col: usize,
    len: usize,
    replacement: Option<&str>,
) -> egui::Response {
    use egui::text::{LayoutJob, TextFormat};
    let font = egui::FontId::monospace(12.0);
    let mut job = LayoutJob::default();
    job.append(
        &format!("{location:>8}  "),
        0.0,
        TextFormat::simple(font.clone(), PALETTE.text_faint),
    );
    let before: String = text.chars().take(col).collect();
    let hit: String = text.chars().skip(col).take(len).collect();
    let after: String = text.chars().skip(col + len).collect();
    job.append(
        &before,
        0.0,
        TextFormat::simple(font.clone(), PALETTE.text_dim),
    );
    let mut hl = TextFormat::simple(font.clone(), PALETTE.text);
    hl.background = PALETTE.accent_bg;
    if let Some(new) = replacement {
        hl.strikethrough = egui::Stroke::new(1.0, PALETTE.error);
        hl.background = PALETTE.error.gamma_multiply(0.18);
        job.append(&hit, 0.0, hl);
        let mut added = TextFormat::simple(font.clone(), PALETTE.text);
        added.background = PALETTE.success.gamma_multiply(0.22);
        job.append(new, 0.0, added);
    } else {
        job.append(&hit, 0.0, hl);
    }
    job.append(&after, 0.0, TextFormat::simple(font, PALETTE.text_dim));
    u.add(egui::Label::new(job).truncate().sense(egui::Sense::click()))
        .on_hover_cursor(egui::CursorIcon::PointingHand)
}

fn usages_view(u: &mut Ui, core: &mut EditorCore, ui: &mut UiState) {
    if ui.search.references.is_some() {
        references_view(u, core, ui);
        return;
    }
    let Some((path, usages)) = &ui.search.usages else {
        widgets::empty_state(
            u,
            icons::LINK,
            "Find usages",
            "Right-click an asset and choose Find usages, or right-click a name in a script and choose Find All References (Shift+F12).",
        );
        return;
    };
    let path = path.clone();
    let mut refresh = false;
    u.horizontal(|u| {
        u.label(RichText::new(&path).monospace().color(PALETTE.text));
        u.label(
            RichText::new(match usages.len() {
                0 => "is not used anywhere".to_string(),
                1 => "is used in 1 place".to_string(),
                n => format!("is used in {n} places"),
            })
            .color(PALETTE.text_faint),
        );
        if widgets::icon_button(u, icons::ARROW_CLOCKWISE, "Search again").clicked() {
            refresh = true;
        }
    });
    let mut open: Option<AssetUsage> = None;
    egui::ScrollArea::vertical()
        .id_salt("usage_results")
        .auto_shrink([false, false])
        .show(u, |u| {
            for (file, list) in by_file(usages, |x| x.file.as_str()) {
                let kind = list[0].kind;
                let unsaved = if list[0].unsaved { "  (unsaved)" } else { "" };
                egui::CollapsingHeader::new(
                    RichText::new(format!(
                        "{}  {file}{unsaved}  · {}  ({})",
                        assets::kind_style(assets::kind_of(file)).0,
                        kind.label(),
                        list.len()
                    ))
                    .color(PALETTE.text),
                )
                .id_salt(("usage_file", file))
                .default_open(true)
                .show(u, |u| {
                    for x in list {
                        let col = x
                            .text
                            .find(x.target.as_str())
                            .map_or(0, |b| x.text[..b].chars().count());
                        if result_row(
                            u,
                            &format!("{}:{}", x.line, x.col),
                            &x.text,
                            col,
                            x.target.chars().count(),
                            None,
                        )
                        .clicked()
                        {
                            open = Some(x.clone());
                        }
                    }
                });
            }
        });
    if refresh {
        show_usages(core, ui, &path);
    }
    if let Some(x) = open {
        open_usage(core, ui, &x);
    }
}

/// Shows a reference in a scene or prefab (a signal connection or field
/// value): selects its entity in the open document, or opens the document
/// (a prefab for editing; a scene after asking about unsaved changes) and
/// selects it there.
pub fn open_site(
    core: &mut EditorCore,
    ui: &mut UiState,
    site: &crate::core::connections::DocumentSite,
) {
    if !site.open {
        assets::open_asset(core, ui, &site.document);
    }
    let shown = core.prefab_mode().unwrap_or(&core.scene_path) == site.document;
    if shown && core.world.contains(site.entity) {
        core.selection.set(Some(site.entity));
        ui.focus_tab(Tab::Inspector);
        ui.status(format!("{}: {}", site.entity_path, site.what));
    } else if !shown {
        ui.status(format!(
            "{} is in {} ({})",
            site.what, site.document, site.entity_path
        ));
    }
}

/// Lists the references of a script symbol, by file.
fn references_view(u: &mut Ui, core: &mut EditorCore, ui: &mut UiState) {
    let Some(sr) = &ui.search.references else {
        return;
    };
    let mut refresh = false;
    u.horizontal(|u| {
        u.label(RichText::new(&sr.detail).monospace().color(PALETTE.text));
        u.label(
            RichText::new(format!(
                "{} · {}",
                sr.kind,
                match sr.refs.len() {
                    1 => "1 reference".to_string(),
                    n => format!("{n} references"),
                }
            ))
            .color(PALETTE.text_faint),
        );
        if widgets::icon_button(u, icons::ARROW_CLOCKWISE, "Search again").clicked() {
            refresh = true;
        }
    });
    let mut open: Option<crate::core::Reference> = None;
    egui::ScrollArea::vertical()
        .id_salt("reference_results")
        .auto_shrink([false, false])
        .show(u, |u| {
            for (file, list) in by_file(&sr.refs, |x| x.location.path.as_str()) {
                egui::CollapsingHeader::new(
                    RichText::new(format!("{file}  ({})", list.len())).color(PALETTE.text),
                )
                .id_salt(("ref_file", file))
                .default_open(true)
                .show(u, |u| {
                    for r in list {
                        let col = r
                            .text
                            .find(sr.name.as_str())
                            .map_or(0, |b| r.text[..b].chars().count());
                        let loc = format!(
                            "{}{}",
                            r.location.line,
                            if r.declaration { " def" } else { "" }
                        );
                        if result_row(u, &loc, &r.text, col, sr.name.chars().count(), None)
                            .clicked()
                        {
                            open = Some(r.clone());
                        }
                    }
                });
            }
        });
    if refresh {
        let (path, at) = sr.origin.clone();
        super::code_nav::find_references(core, ui, &path, at);
    }
    if let Some(r) = open {
        if let Some(site) = &r.site {
            open_site(core, ui, site);
            return;
        }
        let l = &r.location;
        super::script_editor::open_at(core, ui, &l.path, Some((l.line, l.col)));
        if let Some(doc) = ui.scripts.get_mut(&l.path)
            && l.end <= doc.text.len()
        {
            doc.select = Some((l.start, l.end));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn results_group_by_file_in_order() {
        let items = [("a", 1), ("a", 2), ("b", 3), ("a", 4)];
        let g = by_file(&items, |x| x.0);
        let shape: Vec<(&str, usize)> = g.iter().map(|(f, l)| (*f, l.len())).collect();
        assert_eq!(shape, vec![("a", 2), ("b", 1), ("a", 1)]);
    }

    #[test]
    fn find_in_files_lists_signal_connections_naming_the_query() {
        let dir = tempfile::tempdir().unwrap();
        let mut core = EditorCore::open(dir.path(), true).unwrap();
        core.write_script("scripts/plate.spk", "signal pressed()\n", false)
            .unwrap();
        core.write_script("scripts/door.spk", "pub fn open_door() {\n}\n", false)
            .unwrap();
        let plate = core.create_entity("Plate", None, None).unwrap();
        let door = core.create_entity("Door", None, None).unwrap();
        core.attach_script(plate, "scripts/plate.spk").unwrap();
        core.attach_script(door, "scripts/door.spk").unwrap();
        core.connect_signal(
            plate,
            0,
            ember_runtime::core::SignalConnection {
                signal: "pressed".into(),
                target: door,
                function: "open_door".into(),
                ..Default::default()
            },
        )
        .unwrap();
        let mut ui = UiState::default();
        ui.search.query = "open_door".into();
        run_search(&core, &mut ui);
        assert_eq!(ui.search.results.len(), 1, "the declaration");
        assert_eq!(ui.search.connections.len(), 1);
        assert_eq!(ui.search.connections[0].target_path, "Door");
        ui.search.query = "nothing_like_it".into();
        run_search(&core, &mut ui);
        assert!(ui.search.connections.is_empty());
    }

    #[test]
    fn find_in_files_sees_unsaved_text_and_opens_matches_selected() {
        let dir = tempfile::tempdir().unwrap();
        let mut core = EditorCore::open(dir.path(), true).unwrap();
        core.write_script(
            "scripts/a.spk",
            "fn on_start() {\n    print(\"hp\")\n}\n",
            false,
        )
        .unwrap();
        let mut ui = UiState::default();
        super::super::script_editor::open(&mut core, &mut ui, "scripts/a.spk");
        // Unsaved edit adds a second match.
        ui.scripts
            .get_mut("scripts/a.spk")
            .unwrap()
            .text
            .push_str("// hp again\n");
        ui.search.query = "hp".into();
        run_search(&core, &mut ui);
        assert_eq!(ui.search.results.len(), 2);
        assert_eq!(
            ui.search.searched.as_ref().map(|s| s.0.as_str()),
            Some("hp")
        );
        let m = ui.search.results[0].clone();
        open_match(&mut core, &mut ui, &m);
        let doc = &ui.scripts["scripts/a.spk"];
        let (s, e) = doc.select.unwrap();
        assert_eq!(&doc.text[s..e], "hp");
        // Empty query clears.
        ui.search.query.clear();
        run_search(&core, &mut ui);
        assert!(ui.search.results.is_empty() && ui.search.searched.is_none());
    }

    #[test]
    fn find_in_files_results_follow_renames_and_edits() {
        let dir = tempfile::tempdir().unwrap();
        let mut core = EditorCore::open(dir.path(), true).unwrap();
        core.write_script(
            "scripts/a.spk",
            "fn on_start() {\n    print(\"hp\")\n}\n",
            false,
        )
        .unwrap();
        let mut ui = UiState::default();
        ui.search.query = "hp".into();
        run_search(&core, &mut ui);
        assert_eq!(ui.search.results[0].path, "scripts/a.spk");
        assert!(!refresh_if_stale(&core, &mut ui), "nothing changed");
        // Renamed: the results point at the new file.
        core.rename_asset("scripts/a.spk", "scripts/health.spk")
            .unwrap();
        // Typed but not run: the refresh keeps it and searches "hp" again.
        ui.search.query = "hpx".into();
        assert!(refresh_if_stale(&core, &mut ui));
        assert_eq!(ui.search.query, "hpx");
        let paths: Vec<_> = ui.search.results.iter().map(|m| m.path.as_str()).collect();
        assert_eq!(paths, vec!["scripts/health.spk"]);
        // An edit elsewhere adds a match; an unsaved one too.
        core.write_script("scripts/b.spk", "// hp\n", false)
            .unwrap();
        assert!(refresh_if_stale(&core, &mut ui));
        assert_eq!(ui.search.results.len(), 2);
        super::super::script_editor::open(&mut core, &mut ui, "scripts/b.spk");
        ui.scripts.get_mut("scripts/b.spk").unwrap().text = "// nothing\n".into();
        assert!(refresh_if_stale(&core, &mut ui));
        assert_eq!(ui.search.results.len(), 1);
        // Undoing the rename moves the results back.
        core.undo().unwrap();
        assert!(refresh_if_stale(&core, &mut ui));
        assert!(
            ui.search.results.iter().any(|m| m.path == "scripts/a.spk"),
            "{:?}",
            ui.search.results
        );
    }

    #[test]
    fn usages_open_the_panel() {
        let dir = tempfile::tempdir().unwrap();
        let mut core = EditorCore::open(dir.path(), true).unwrap();
        core.write_script(
            "scripts/a.spk",
            "fn on_start() {\n    print(\"audio/x.wav\")\n}\n",
            false,
        )
        .unwrap();
        let mut ui = UiState::default();
        show_usages(&mut core, &mut ui, "audio/x.wav");
        assert_eq!(ui.search.mode, SearchMode::Usages);
        let (p, list) = ui.search.usages.as_ref().unwrap();
        assert_eq!(p, "audio/x.wav");
        assert_eq!(list.len(), 1);
        let x = list[0].clone();
        open_usage(&mut core, &mut ui, &x);
        assert_eq!(ui.scripts["scripts/a.spk"].goto, Some((2, 12)));
    }

    #[test]
    fn find_requests_go_to_the_active_script_only() {
        let dir = tempfile::tempdir().unwrap();
        let mut core = EditorCore::open(dir.path(), true).unwrap();
        core.write_script("scripts/a.spk", "fn on_start() {\n}\n", false)
            .unwrap();
        let mut ui = UiState::default();
        request_find(&mut ui, FindRequest::Find);
        assert!(ui.status.is_some(), "explains what to do without a script");
        super::super::script_editor::open(&mut core, &mut ui, "scripts/a.spk");
        ui.apply_tab_requests();
        request_find(&mut ui, FindRequest::Replace);
        assert_eq!(
            ui.scripts["scripts/a.spk"].find_request,
            Some(FindRequest::Replace)
        );
    }
}
