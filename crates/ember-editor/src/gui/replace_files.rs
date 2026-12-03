//! "Replace in files" in the Search panel (Ctrl+Shift+H).
//!
//! Replacing across a project is the one search operation that writes many
//! files at once, so it is never blind: the find results *are* the preview
//! (every row shows the match struck out and the replacement after it), each
//! file can be left out with its checkbox, and nothing is written until the
//! user presses the button. The replacement uses exactly the query and
//! options of the listed results (not text typed since), and refuses while
//! the list is truncated, so it never changes a match the user did not see.
//!
//! Scripts with unsaved edits in the script editor are left out and cannot
//! be ticked: replacing on disk under an open buffer would make the next
//! save a conflict. Each file goes to the core
//! ([`EditorCore::replace_in_scripts`]) with the content hash it had when
//! searched, so a file changed on disk since the preview is refused
//! (nothing is written, the search runs again so the preview shows what is
//! there now). The core writes the files as one undo step; afterwards,
//! clean open documents show the new text and the search runs again.

use std::collections::BTreeSet;

use egui::{RichText, Ui};

use super::search_panel::{self, SearchMode};
use super::state::UiState;
use super::theme::PALETTE;
use super::{icons, widgets};
use crate::core::{EditorCore, EditorError, ReplaceFile};

/// The replace part of the Search panel.
#[derive(Debug, Default)]
pub struct ReplaceState {
    /// The replace row is shown (results show the preview).
    pub open: bool,
    /// The replacement text.
    pub text: String,
    /// Result files the user left out.
    pub excluded: BTreeSet<String>,
    /// Focus the replacement field on the next frame.
    pub focus: bool,
}

/// What pressing "Replace" would change.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Plan {
    /// Files to change, in result order, with the hash each had when it
    /// was searched.
    pub files: Vec<ReplaceFile>,
    /// Matches in them.
    pub matches: usize,
    /// Result files left out (by the user or because they are unsaved).
    pub left_out: usize,
}

/// Opens the Search panel with the replace row (Ctrl+Shift+H): the find
/// field is pre-filled as for find in files; the replacement field takes
/// the keyboard once there is something to replace.
pub fn open_replace_in_files(ctx: &egui::Context, core: &EditorCore, ui: &mut UiState) {
    search_panel::open_find_in_files(ctx, core, ui);
    let st = &mut ui.search;
    st.replace.open = true;
    if st.searched.is_some() && !st.query.is_empty() {
        st.focus = false;
        st.replace.focus = true;
    }
}

/// Why the file at `path` cannot be part of a replacement now, if so.
pub fn blocked_reason(ui: &UiState, path: &str) -> Option<&'static str> {
    ui.scripts
        .get(path)
        .filter(|d| d.dirty())
        .map(|_| "Unsaved changes in the script editor: save or revert them to include this file")
}

/// Is the file at `path` part of the replacement?
pub fn included(ui: &UiState, path: &str) -> bool {
    !ui.search.replace.excluded.contains(path) && blocked_reason(ui, path).is_none()
}

/// What a replacement would change, or why there is nothing to do.
///
/// # Errors
/// A sentence for the user: no search yet, the search text or options
/// changed since, too many matches to preview, no matches, or every file
/// left out.
pub fn plan(ui: &UiState) -> Result<Plan, &'static str> {
    let st = &ui.search;
    let Some((query, opts)) = &st.searched else {
        return Err("Search first (Enter in the find field)");
    };
    if *query != st.query || *opts != st.options {
        return Err("The search changed: press Enter to search again and preview");
    }
    if st.truncated {
        return Err("Too many matches to preview: narrow the search");
    }
    if st.results.is_empty() {
        return Err("Nothing to replace");
    }
    let mut plan = Plan {
        files: Vec::new(),
        matches: 0,
        left_out: 0,
    };
    for (file, matches) in search_panel::by_file(&st.results, |m| m.path.as_str()) {
        if included(ui, file) {
            plan.files.push(ReplaceFile {
                path: file.to_string(),
                hash: matches.first().map(|m| m.hash.clone()),
            });
            plan.matches += matches.len();
        } else {
            plan.left_out += 1;
        }
    }
    if plan.files.is_empty() {
        return Err("Every file is left out");
    }
    Ok(plan)
}

/// Replaces the previewed matches in the files kept in the preview (one
/// undo step), shows the new text in clean open documents and searches
/// again. Does nothing when [`plan`] refuses.
pub fn apply(core: &mut EditorCore, ui: &mut UiState) {
    let Ok(plan) = plan(ui) else {
        return;
    };
    let Some((query, opts)) = ui.search.searched.clone() else {
        return;
    };
    let replacement = ui.search.replace.text.clone();
    match core.replace_in_scripts(&query, &replacement, opts, Some(&plan.files)) {
        Ok(report) => {
            // Clean open documents take the new text now (not at the next
            // disk check).
            for f in &report.files {
                if let Some(doc) = ui.scripts.get_mut(&f.path)
                    && !doc.dirty()
                {
                    doc.disk_mtime = None;
                }
            }
            super::script_editor::sync_with_disk(core, ui);
            ui.search.replace.excluded.clear();
            search_panel::run_search(core, ui);
            let n = report.files.len();
            let done = format!(
                "Replaced {} occurrence{} in {n} file{}",
                report.replaced,
                if report.replaced == 1 { "" } else { "s" },
                if n == 1 { "" } else { "s" },
            );
            let broken: Vec<&str> = report
                .files
                .iter()
                .filter(|f| f.errors)
                .map(|f| f.path.as_str())
                .collect();
            if broken.is_empty() {
                ui.status(format!("{done}. Edit → Undo puts them back."));
            } else {
                ui.error(format!(
                    "{done}, but {} no longer compile{}. Edit → Undo puts everything back.",
                    broken.join(", "),
                    if broken.len() == 1 { "s" } else { "" }
                ));
            }
        }
        Err(EditorError::Conflict(why)) => {
            // Show what the files hold now; the user checks and replaces again.
            search_panel::run_search(core, ui);
            ui.error(format!(
                "Replace refused: {why}. The results show the files as they are now."
            ));
        }
        Err(e) => ui.error(format!("Replace failed: {e}")),
    }
}

/// The toggle in the find row that shows or hides the replace row.
pub fn toggle_button(u: &mut Ui, ui: &mut UiState) {
    let st = &mut ui.search.replace;
    if widgets::icon_toggle(
        u,
        st.open,
        icons::ARROWS_LEFT_RIGHT,
        "Replace in files (Ctrl+Shift+H)",
    )
    .clicked()
    {
        st.open = !st.open;
        st.focus = st.open;
    }
}

/// The replace row under the find field: the replacement and the button
/// with what it will do. Returns `true` when the button was pressed.
pub fn replace_row(u: &mut Ui, ui: &mut UiState) -> bool {
    let plan = plan(ui);
    let mut go = false;
    u.horizontal(|u| {
        // The field lines up under the find field (after the toggle).
        u.add_visible(
            false,
            egui::Button::new(RichText::new(icons::ARROWS_LEFT_RIGHT).size(15.0))
                .min_size(egui::vec2(26.0, 24.0)),
        );
        let st = &mut ui.search.replace;
        let r = u.add(
            egui::TextEdit::singleline(&mut st.text)
                .hint_text("Replace with")
                .desired_width((u.available_width() - 120.0).clamp(120.0, 420.0)),
        );
        if std::mem::take(&mut st.focus) {
            r.request_focus();
        }
        let label = match &plan {
            Ok(p) => format!(
                "Replace in {} file{}",
                p.files.len(),
                if p.files.len() == 1 { "" } else { "s" }
            ),
            Err(_) => "Replace".to_string(),
        };
        let tip = match &plan {
            Ok(p) => format!(
                "Replace {} match{} in {} file{}{} (one undo step)",
                p.matches,
                if p.matches == 1 { "" } else { "es" },
                p.files.len(),
                if p.files.len() == 1 { "" } else { "s" },
                match p.left_out {
                    0 => String::new(),
                    n => format!("; {n} left out"),
                }
            ),
            Err(why) => (*why).to_string(),
        };
        if u.add_enabled(plan.is_ok(), egui::Button::new(label))
            .on_hover_text(&tip)
            .on_disabled_hover_text(&tip)
            .clicked()
        {
            go = true;
        }
    });
    if let Err(why) = &plan
        && ui.search.searched.is_some()
    {
        u.label(RichText::new(*why).small().color(PALETTE.text_faint));
    }
    go
}

/// The checkbox before a result file's name while replacing. Returns
/// `true` when the user toggled it.
pub fn file_checkbox(u: &mut Ui, ui: &UiState, file: &str) -> bool {
    let blocked = blocked_reason(ui, file);
    let mut on = included(ui, file);
    let r = u.add_enabled(blocked.is_none(), egui::Checkbox::without_text(&mut on));
    match blocked {
        Some(why) => r.on_disabled_hover_text(why).changed(),
        None => r
            .on_hover_text("Include this file in the replacement")
            .changed(),
    }
}

/// Flips whether `file` is left out of the replacement.
pub fn toggle_file(ui: &mut UiState, file: &str) {
    let ex = &mut ui.search.replace.excluded;
    if !ex.remove(file) {
        ex.insert(file.to_string());
    }
}

/// Is the panel showing the replace preview?
pub fn previewing(ui: &UiState) -> bool {
    ui.search.mode == SearchMode::Text && ui.search.replace.open
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::SearchOptions;

    fn setup() -> (tempfile::TempDir, EditorCore, UiState) {
        let dir = tempfile::tempdir().unwrap();
        let mut core = EditorCore::open(dir.path(), true).unwrap();
        for p in ["scripts/a.spk", "scripts/b.spk", "scripts/c.spk"] {
            core.write_script(p, "fn on_start() {\n    print(\"hp hp\")\n}\n", false)
                .unwrap();
        }
        (dir, core, UiState::default())
    }

    #[test]
    fn the_plan_follows_the_preview() {
        let (_dir, mut core, mut ui) = setup();
        assert_eq!(plan(&ui), Err("Search first (Enter in the find field)"));
        ui.search.query = "hp".into();
        search_panel::run_search(&core, &mut ui);
        let p = plan(&ui).unwrap();
        assert_eq!(p.files.len(), 3);
        assert_eq!(p.matches, 6);
        toggle_file(&mut ui, "scripts/b.spk");
        // An unsaved document is left out and cannot be ticked.
        super::super::script_editor::open(&mut core, &mut ui, "scripts/c.spk");
        ui.scripts
            .get_mut("scripts/c.spk")
            .unwrap()
            .text
            .push_str("// x\n");
        assert!(blocked_reason(&ui, "scripts/c.spk").is_some());
        let p = plan(&ui).unwrap();
        let paths: Vec<&str> = p.files.iter().map(|f| f.path.as_str()).collect();
        assert_eq!(paths, vec!["scripts/a.spk"]);
        assert!(p.files[0].hash.is_some(), "the previewed text's hash");
        assert_eq!(p.left_out, 2);
        toggle_file(&mut ui, "scripts/a.spk");
        assert_eq!(plan(&ui), Err("Every file is left out"));
        toggle_file(&mut ui, "scripts/a.spk");
        // Typing a new query (or toggling an option) needs a new search.
        ui.search.query = "h".into();
        assert!(plan(&ui).is_err());
        ui.search.query = "hp".into();
        ui.search.options = SearchOptions {
            case_sensitive: true,
            whole_word: false,
        };
        assert!(plan(&ui).is_err());
        ui.search.options = SearchOptions::default();
        ui.search.truncated = true;
        assert!(plan(&ui).is_err());
    }

    #[test]
    fn a_file_changed_since_the_preview_is_not_replaced() {
        let (dir, mut core, mut ui) = setup();
        ui.search.query = "hp".into();
        search_panel::run_search(&core, &mut ui);
        assert_eq!(ui.search.results.len(), 6);
        // After the preview, a.spk gains another match (saved elsewhere).
        let changed = "fn on_start() {\n    print(\"hp hp\")\n    let secret_hp = 1\n}\n";
        std::fs::write(dir.path().join("scripts/a.spk"), changed).unwrap();
        ui.search.replace.text = "X".into();
        apply(&mut core, &mut ui);
        let read = |p: &str| std::fs::read_to_string(dir.path().join(p)).unwrap();
        assert_eq!(read("scripts/a.spk"), changed, "not replaced");
        assert!(
            read("scripts/b.spk").contains("hp hp"),
            "nothing replaced at all"
        );
        let status = ui.status.as_ref().map(|s| s.0.clone()).unwrap_or_default();
        assert!(status.contains("scripts/a.spk"), "{status}");
        // The preview now shows the new match; replacing again works.
        assert_eq!(ui.search.results.len(), 7);
        apply(&mut core, &mut ui);
        assert!(read("scripts/a.spk").contains("secret_X"));
    }

    #[test]
    fn apply_writes_the_kept_files_and_refreshes_open_documents() {
        let (dir, mut core, mut ui) = setup();
        super::super::script_editor::open(&mut core, &mut ui, "scripts/a.spk");
        ui.search.query = "hp".into();
        search_panel::run_search(&core, &mut ui);
        toggle_file(&mut ui, "scripts/b.spk");
        ui.search.replace.text = "health".into();
        apply(&mut core, &mut ui);
        let read = |p: &str| std::fs::read_to_string(dir.path().join(p)).unwrap();
        assert!(read("scripts/a.spk").contains("health health"));
        assert!(read("scripts/b.spk").contains("hp hp"), "left out");
        assert!(read("scripts/c.spk").contains("health health"));
        let doc = &ui.scripts["scripts/a.spk"];
        assert!(doc.text.contains("health health") && !doc.dirty());
        // The search ran again: only the file left out still matches.
        assert!(ui.search.results.iter().all(|m| m.path == "scripts/b.spk"));
        assert!(ui.search.replace.excluded.is_empty());
        assert!(ui.status.as_ref().is_some_and(|s| s.0.contains("Undo")));
        core.undo().unwrap();
        assert!(read("scripts/a.spk").contains("hp hp"));
        assert!(read("scripts/c.spk").contains("hp hp"));
    }
}
