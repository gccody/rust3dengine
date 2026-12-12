//! Code navigation in the script editor: go to definition (F12,
//! Ctrl+click), find all references (Shift+F12, listed in the Search
//! panel's Usages tab), rename symbol (F2, with a preview), hover
//! information, signature help while typing a call, and the editor's
//! right-click menu.
//!
//! The answers come from the Spark type checker through
//! [`EditorCore::script_symbol_at`] and friends (see `core::code_nav`), with
//! the open buffers standing in for their files, so they match what the
//! compiler does. This module turns them into editor actions: which tab to
//! open, what to select, what to show. Engine API symbols open the API
//! reference at their row instead of a file.
//!
//! A rename confined to the edited file changes only its buffer, as one
//! step of the editor's text undo. A rename across files saves every file
//! it changes (one undo step for all of them, like Replace in Files); Undo
//! in any of those files, untouched since, takes the whole rename back.

use std::collections::HashMap;
use std::hash::{Hash, Hasher};

use egui::text::{CCursor, CCursorRange};
use egui::{RichText, Ui};

use super::commands::Command;
use super::state::{ScriptDoc, Tab, UiState};
use super::theme::PALETTE;
use crate::core::{EditorCore, RenamePlan, SymbolInfo};

/// What a navigation gesture in the editor asked for (performed after the
/// editor was drawn, when the document is no longer borrowed).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NavRequest {
    /// Go to the definition of the symbol at the byte offset.
    Definition(usize),
    /// List the references of the symbol at the byte offset.
    References(usize),
    /// Rename the symbol at the byte offset.
    Rename(usize),
}

/// The open Rename Symbol window.
#[derive(Debug)]
pub struct RenameDialog {
    /// The script the rename started in.
    pub path: String,
    /// Byte offset of the symbol in it.
    pub offset: usize,
    /// The symbol's current name.
    pub old_name: String,
    /// What it is (`fn twice(x: int) -> int`).
    pub detail: String,
    /// The new name being typed.
    pub input: String,
    /// The preview for `input` (or why there is none).
    pub plan: Option<Result<RenamePlan, String>>,
    /// The input the preview was computed for.
    pub planned_for: String,
    /// Focus the field on the next frame.
    pub focus: bool,
}

/// Hover information for a name.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HoverInfo {
    /// Kind (`function`, `engine method`).
    pub kind: String,
    /// Signature or type.
    pub detail: String,
    /// Documentation (doc comment, or the API reference's description).
    pub doc: Option<String>,
    /// Where it is declared (`scripts/util.spk:3`), when elsewhere.
    pub location: Option<String>,
}

/// A call's signature as signature help shows it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SignatureHelp {
    /// `twice(x: int) -> int`.
    pub label: String,
    /// Byte ranges of the parameters in `label`.
    pub params: Vec<(usize, usize)>,
    /// The parameter the cursor is in.
    pub active: usize,
    /// One-line documentation.
    pub doc: String,
}

/// Cached navigation answers of one document (recomputed when its text or
/// the queried position changes).
#[derive(Debug, Default)]
pub struct NavCache {
    hover: Option<(u64, usize, Option<HoverInfo>)>,
    signature: Option<(u64, usize, Option<SignatureHelp>)>,
    /// The last symbol index built from text that indexed anything
    /// (signature help falls back to it while the call is half typed).
    last_index: Option<std::rc::Rc<spark::SymbolIndex>>,
    /// The `(` of the call whose signature help is open (opened by typing
    /// in the call or Ctrl+Shift+Space; closed by Escape or by leaving the
    /// call).
    pub active_call: Option<usize>,
}

fn text_hash(text: &str) -> u64 {
    let mut h = std::collections::hash_map::DefaultHasher::new();
    text.hash(&mut h);
    h.finish()
}

fn char_to_byte(text: &str, chars: usize) -> usize {
    text.char_indices()
        .nth(chars)
        .map_or(text.len(), |(i, _)| i)
}

/// The cursor of `path`'s editor as a byte offset.
pub fn caret(ctx: &egui::Context, ui: &UiState, path: &str) -> Option<usize> {
    let doc = ui.scripts.get(path)?;
    let state = egui::TextEdit::load_state(ctx, super::script_editor::editor_id(path))?;
    let index = state.cursor.char_range()?.primary.index.0;
    Some(char_to_byte(&doc.text, index))
}

/// Unsaved buffers of open scripts (queries see what the user sees).
pub fn overrides(ui: &UiState) -> HashMap<String, String> {
    super::search_panel::unsaved_scripts(ui)
        .into_iter()
        .collect()
}

/// Runs a script-editor command on `path`.
pub fn run(cmd: Command, ctx: &egui::Context, core: &mut EditorCore, ui: &mut UiState, path: &str) {
    if let Some(op) = cmd.line_edit() {
        super::script_editor::line_edit_in(ctx, ui, path, op);
        return;
    }
    match cmd {
        Command::GoToLine => super::script_editor::open_goto_line(ui, path),
        Command::ToggleComment => super::script_editor::toggle_comment_in(ctx, ui, path),
        Command::SignatureHelp => {
            if let Some(doc) = ui.scripts.get_mut(path) {
                doc.signature_forced = true;
            }
            ctx.memory_mut(|m| m.request_focus(super::script_editor::editor_id(path)));
        }
        Command::GoToDefinition | Command::FindReferences | Command::RenameSymbol => {
            let Some(offset) = caret(ctx, ui, path) else {
                ui.status("Click a name in the script first");
                return;
            };
            let req = match cmd {
                Command::GoToDefinition => NavRequest::Definition(offset),
                Command::FindReferences => NavRequest::References(offset),
                _ => NavRequest::Rename(offset),
            };
            handle(req, ctx, core, ui, path);
        }
        _ => {}
    }
}

/// Performs a navigation request made in `path`'s editor.
pub fn handle(
    req: NavRequest,
    ctx: &egui::Context,
    core: &mut EditorCore,
    ui: &mut UiState,
    path: &str,
) {
    match req {
        NavRequest::Definition(at) => go_to_definition(ctx, core, ui, path, at),
        NavRequest::References(at) => find_references(core, ui, path, at),
        NavRequest::Rename(at) => start_rename(core, ui, path, at),
    }
}

fn symbol_at(
    core: &EditorCore,
    ui: &UiState,
    path: &str,
    at: usize,
) -> Option<crate::core::SymbolHit> {
    let text = &ui.scripts.get(path)?.text;
    core.script_symbol_at(path, text, at, &overrides(ui))
        .ok()
        .flatten()
}

/// Opens the declaration of the symbol at byte `at` of `path`, selecting
/// its name; engine symbols open the API reference at their entry.
pub fn go_to_definition(
    ctx: &egui::Context,
    core: &mut EditorCore,
    ui: &mut UiState,
    path: &str,
    at: usize,
) {
    let Some(hit) = symbol_at(core, ui, path, at) else {
        ui.status("No symbol here to go to (put the cursor on a name)");
        return;
    };
    let info = hit.info;
    if info.key.kind.is_engine() {
        open_api_doc(ui, &info.key.name);
        return;
    }
    let Some(def) = info.definition else {
        ui.status(format!("`{}` has no declaration in a script", info.name));
        return;
    };
    super::script_editor::open_at(core, ui, &def.path, Some((def.line, def.col)));
    if let Some(doc) = ui.scripts.get_mut(&def.path)
        && def.end > def.start
        && def.end <= doc.text.len()
    {
        doc.select = Some((def.start, def.end));
    }
    ui.focus.scope = Some(Tab::Script(def.path.clone()));
    ctx.memory_mut(|m| m.request_focus(super::script_editor::editor_id(&def.path)));
    let where_ = if def.path == path {
        format!("line {}", def.line)
    } else {
        format!("{}:{}", def.path, def.line)
    };
    ui.status(format!("{} ({where_})", info.detail));
}

/// Opens the scripting API reference at the entry for an engine symbol
/// (`audio.play`, `entity.position`, `math.sqrt`).
pub fn open_api_doc(ui: &mut UiState, name: &str) {
    super::doc_viewer::open(ui, "scripting-api.md");
    if let Some(viewer) = &mut ui.doc_viewer {
        match viewer.find_api(name) {
            Some(spot) => {
                viewer.highlight(spot);
                ui.status(format!("`{name}` in the scripting API reference"));
            }
            None => ui.status(format!(
                "`{name}` is built into the language; see the scripting API reference"
            )),
        }
    }
}

/// Lists every reference to the symbol at `at` in the Search panel.
pub fn find_references(core: &mut EditorCore, ui: &mut UiState, path: &str, at: usize) {
    let Some(text) = ui.scripts.get(path).map(|d| d.text.clone()) else {
        return;
    };
    match core.script_references(path, &text, at, &overrides(ui)) {
        Ok(Some((hit, refs))) => {
            let n = refs.len();
            let name = hit.info.name.clone();
            ui.search.references = Some(super::search_panel::SymbolRefs {
                name: name.clone(),
                detail: hit.info.detail.clone(),
                kind: hit.info.key.kind.name().to_string(),
                origin: (path.to_string(), at),
                refs,
            });
            ui.search.usages = None;
            ui.search.mode = super::search_panel::SearchMode::Usages;
            ui.focus_tab(Tab::Search);
            ui.status(match n {
                0 | 1 => format!("`{name}` is not used anywhere else"),
                n => format!("`{name}`: {n} references"),
            });
        }
        Ok(None) => ui.status("No symbol here (put the cursor on a name)"),
        Err(e) => ui.error(e.to_string()),
    }
}

/// Opens the Rename Symbol window for the symbol at `at`.
pub fn start_rename(core: &EditorCore, ui: &mut UiState, path: &str, at: usize) {
    let Some(hit) = symbol_at(core, ui, path, at) else {
        ui.status("No symbol here to rename (put the cursor on a name)");
        return;
    };
    let kind = hit.info.key.kind;
    if !kind.renamable() {
        ui.status(if kind == spark::SymbolKind::Module {
            format!(
                "`{}` names a module: rename its file in the Assets panel",
                hit.info.name
            )
        } else {
            format!(
                "`{}` is part of the engine API and cannot be renamed",
                hit.info.name
            )
        });
        return;
    }
    ui.rename = Some(RenameDialog {
        path: path.to_string(),
        offset: hit.at.start,
        old_name: hit.info.name.clone(),
        detail: hit.info.detail,
        input: hit.info.name,
        plan: None,
        planned_for: String::new(),
        focus: true,
    });
}

/// Draws the Rename Symbol window (when open).
pub fn rename_window(ctx: &egui::Context, core: &mut EditorCore, ui: &mut UiState) {
    let Some(mut dlg) = ui.rename.take() else {
        return;
    };
    // The preview follows the typed name.
    if dlg.planned_for != dlg.input {
        dlg.planned_for = dlg.input.clone();
        dlg.plan = (dlg.input != dlg.old_name).then(|| {
            let text = ui.scripts.get(&dlg.path).map(|d| d.text.clone());
            match text {
                Some(text) => core
                    .plan_rename(
                        &dlg.path,
                        &text,
                        dlg.offset,
                        dlg.input.trim(),
                        &overrides(ui),
                    )
                    .map_err(|e| e.to_string()),
                None => Err("the script is no longer open".into()),
            }
        });
    }
    let mut open = true;
    let mut apply = false;
    let mut cancel = false;
    egui::Window::new(format!("Rename `{}`", dlg.old_name))
        .id(egui::Id::unique("rename_symbol"))
        .collapsible(false)
        .resizable(true)
        .default_width(460.0)
        .anchor(egui::Align2::CENTER_TOP, [0.0, 80.0])
        .open(&mut open)
        .show(ctx, |w| {
            w.label(
                RichText::new(&dlg.detail)
                    .monospace()
                    .color(PALETTE.text_dim),
            );
            let r = w.add(
                egui::TextEdit::singleline(&mut dlg.input)
                    .desired_width(f32::INFINITY)
                    .font(egui::TextStyle::Monospace),
            );
            if dlg.focus {
                r.request_focus();
                dlg.focus = false;
            }
            let enter = r.lost_focus() && w.input(|i| i.key_pressed(egui::Key::Enter));
            if w.input(|i| i.key_pressed(egui::Key::Escape)) {
                cancel = true;
            }
            w.add_space(4.0);
            let ready = match &dlg.plan {
                None => {
                    w.label(RichText::new("Type the new name.").color(PALETTE.text_faint));
                    false
                }
                Some(Err(e)) => {
                    w.label(RichText::new(e).color(PALETTE.warning));
                    false
                }
                Some(Ok(plan)) => {
                    rename_preview(w, ui, plan);
                    !plan.files.is_empty()
                }
            };
            w.add_space(4.0);
            w.horizontal(|w| {
                if w.add_enabled(ready, egui::Button::new("Rename")).clicked() || (enter && ready) {
                    apply = true;
                }
                if w.button("Cancel").clicked() {
                    cancel = true;
                }
            });
        });
    if apply {
        if let Some(Ok(plan)) = dlg.plan.take() {
            apply_rename(ctx, core, ui, &dlg.path, &plan);
        }
        return;
    }
    if open && !cancel {
        ui.rename = Some(dlg);
    } else {
        ctx.memory_mut(|m| m.request_focus(super::script_editor::editor_id(&dlg.path)));
    }
}

fn rename_preview(w: &mut Ui, ui: &UiState, plan: &RenamePlan) {
    let n = plan.count();
    let files = plan.files.len();
    w.label(format!(
        "{n} occurrence{} in {files} file{}",
        if n == 1 { "" } else { "s" },
        if files == 1 { "" } else { "s" }
    ));
    egui::ScrollArea::vertical()
        .max_height(220.0)
        .auto_shrink([false, true])
        .show(w, |w| {
            for f in &plan.files {
                let unsaved = ui.scripts.get(&f.path).is_some_and(ScriptDoc::dirty);
                w.label(
                    RichText::new(format!(
                        "{}{}",
                        f.path,
                        if unsaved { "  (unsaved changes)" } else { "" }
                    ))
                    .strong(),
                );
                for r in f.references.iter().take(50) {
                    w.label(
                        RichText::new(format!("  {}:  {}", r.location.line, r.text))
                            .monospace()
                            .small()
                            .color(PALETTE.text_dim),
                    );
                }
            }
        });
    let docs = plan.document_count();
    if docs > 0 {
        w.add_space(4.0);
        w.label(format!(
            "{docs} signal connection{} or field value{} in scenes and prefabs",
            if docs == 1 { "" } else { "s" },
            if docs == 1 { "" } else { "s" }
        ));
        egui::ScrollArea::vertical()
            .id_salt("rename_documents")
            .max_height(160.0)
            .auto_shrink([false, true])
            .show(w, |w| {
                if !plan.open_sites.is_empty() {
                    w.label(
                        RichText::new(format!(
                            "{} (open, unsaved until you save it)",
                            plan.open_sites[0].document
                        ))
                        .strong(),
                    );
                    for s in &plan.open_sites {
                        w.label(
                            RichText::new(format!("  {}  ({})", s.what, s.entity_path))
                                .monospace()
                                .small()
                                .color(PALETTE.text_dim),
                        );
                    }
                }
                for d in &plan.documents {
                    w.label(RichText::new(&d.path).strong());
                    for s in &d.sites {
                        w.label(
                            RichText::new(format!("  {}  ({})", s.what, s.entity_path))
                                .monospace()
                                .small()
                                .color(PALETTE.text_dim),
                        );
                    }
                }
            });
    }
    for s in &plan.skipped {
        w.label(RichText::new(format!("Not updated: {s}")).color(PALETTE.warning));
    }
    for e in &plan.errors {
        w.label(RichText::new(format!("After the rename: {e}")).color(PALETTE.warning));
    }
    if files > 1 || docs > 0 {
        w.label(
            RichText::new(
                "Renaming saves these files as one step: Undo in any of them takes the whole rename back.",
            )
            .small()
            .color(PALETTE.text_faint),
        );
    }
}

/// Applies a rename: in the buffer alone when it stays in the edited
/// file, else saved to every file as one undo step.
pub fn apply_rename(
    ctx: &egui::Context,
    core: &mut EditorCore,
    ui: &mut UiState,
    origin: &str,
    plan: &RenamePlan,
) {
    let n = plan.count();
    let label = format!("Renamed `{}` to `{}`", plan.symbol.name, plan.new_name);
    if plan.files.len() == 1 && plan.files[0].path == origin && plan.document_count() == 0 {
        let f = &plan.files[0];
        let id = super::script_editor::editor_id(origin);
        if let Some(doc) = ui.scripts.get_mut(origin) {
            let caret = caret_chars(ctx, id, &doc.text);
            super::script_editor::record_undo_point(ctx, id, &doc.text);
            doc.text = f.after.clone();
            let c = caret.min(doc.text.chars().count());
            let mut state = egui::TextEdit::load_state(ctx, id).unwrap_or_default();
            state
                .cursor
                .set_char_range(Some(CCursorRange::one(CCursor::new(c))));
            state.store(ctx, id);
        }
        ctx.memory_mut(|m| m.request_focus(id));
        ui.status(format!(
            "{label} ({n} occurrence{}; Ctrl+Z undoes)",
            if n == 1 { "" } else { "s" }
        ));
        return;
    }
    // Files planned from disk must not have changed since the preview.
    let from_disk: Vec<String> = plan
        .files
        .iter()
        .filter(|f| !ui.scripts.get(&f.path).is_some_and(ScriptDoc::dirty))
        .map(|f| f.path.clone())
        .collect();
    match core.apply_rename(plan, &from_disk) {
        Ok(written) => {
            for p in &written {
                if let Some(f) = plan.files.iter().find(|f| &f.path == p)
                    && let Some(doc) = ui.scripts.get_mut(p)
                {
                    doc.text = f.after.clone();
                    doc.saved = f.after.clone();
                    doc.disk_mtime = None;
                }
            }
            super::script_editor::sync_with_disk(core, ui);
            let docs = plan.document_count();
            ui.status(format!(
                "{label} in {} files ({n} occurrences{}). Undo takes it back everywhere.",
                written.len(),
                if docs > 0 {
                    format!(", {docs} in scenes and prefabs")
                } else {
                    String::new()
                }
            ));
        }
        Err(e) => ui.error(format!("Rename failed: {e}")),
    }
    ctx.memory_mut(|m| m.request_focus(super::script_editor::editor_id(origin)));
}

fn caret_chars(ctx: &egui::Context, id: egui::Id, text: &str) -> usize {
    egui::TextEdit::load_state(ctx, id)
        .and_then(|s| s.cursor.char_range())
        .map_or(text.chars().count(), |r| r.primary.index.0)
}

/// Does Undo (`redo`: Redo) in `path`'s editor mean the project's last
/// step — a rename or replace across files that wrote this file, untouched
/// since — rather than the editor's own text undo?
pub fn history_owns_undo(core: &EditorCore, ui: &UiState, path: &str, redo: bool) -> bool {
    ui.scripts
        .get(path)
        .is_some_and(|d| !d.dirty() && core.history.next_step_wrote(path, d.text.as_bytes(), redo))
}

/// Undoes (`redo`: redoes) the project step that owns the script's text
/// (see [`history_owns_undo`]) and refreshes the open scripts it wrote.
pub fn undo_project_step(core: &mut EditorCore, ui: &mut UiState, redo: bool) {
    let r = if redo { core.redo() } else { core.undo() };
    for doc in ui.scripts.values_mut() {
        if !doc.dirty() {
            doc.disk_mtime = None;
        }
    }
    super::script_editor::sync_with_disk(core, ui);
    ui.report(r, |l| {
        l.as_ref()
            .map(|l| format!("{} {l}", if redo { "Redid" } else { "Undid" }))
            .unwrap_or_default()
    });
}

/// Hover information for the name at byte `at` of the document (cached
/// while the text and the position stay the same).
pub fn hover(
    core: &EditorCore,
    doc: &mut ScriptDoc,
    path: &str,
    overrides: &HashMap<String, String>,
    at: usize,
) -> Option<HoverInfo> {
    let h = text_hash(&doc.text);
    if let Some((hh, a, info)) = &doc.nav.hover
        && *hh == h
        && *a == at
    {
        return info.clone();
    }
    let info = core
        .script_symbol_at(path, &doc.text, at, overrides)
        .ok()
        .flatten()
        .map(|hit| hover_of(&hit.info, path));
    doc.nav.hover = Some((h, at, info.clone()));
    info
}

/// Hover information of a symbol seen from the script at `path` (engine
/// symbols take their signature and description from the API reference).
pub fn hover_of(info: &SymbolInfo, path: &str) -> HoverInfo {
    let kind = info.key.kind;
    let mut detail = info.detail.clone();
    let mut doc = info.doc.clone();
    if kind.is_engine()
        && let Some(item) = super::completion::api_entry(&info.key.name)
        && super::completion::same_arity(&item.detail, &info.detail)
    {
        if !item.detail.is_empty() && item.detail != "property" {
            detail = format!("{}{}", info.key.name, item.detail);
        }
        if !item.doc.is_empty() {
            doc = Some(item.doc);
        }
    }
    let location = info
        .definition
        .as_ref()
        .filter(|d| d.path != path)
        .map(|d| format!("{}:{}", d.path, d.line));
    HoverInfo {
        kind: kind.name().to_string(),
        detail,
        doc,
        location,
    }
}

/// Shows hover information as a tooltip.
pub fn hover_tooltip(u: &Ui, info: &HoverInfo) {
    egui::Tooltip::always_open(
        u.ctx().clone(),
        u.layer_id(),
        egui::Id::unique("code_hover_tip"),
        egui::PopupAnchor::Pointer,
    )
    .show(|t| {
        t.set_max_width(460.0);
        t.label(RichText::new(&info.detail).monospace().color(PALETTE.text));
        let mut sub = info.kind.clone();
        if let Some(loc) = &info.location {
            sub.push_str(&format!(" · {loc}"));
        }
        t.label(RichText::new(sub).small().color(PALETTE.text_faint));
        if let Some(d) = &info.doc {
            t.separator();
            t.label(RichText::new(d).color(PALETTE.text_dim));
        }
        t.label(
            RichText::new("F12 / Ctrl+click: go to definition")
                .small()
                .color(PALETTE.text_faint),
        );
    });
}

/// The innermost call whose argument list contains byte `cursor`: the
/// byte offset of its `(` and the number of commas before the cursor at
/// its level. Strings and comments are skipped.
pub fn call_context(text: &str, cursor: usize) -> Option<(usize, usize)> {
    let bytes = text.as_bytes();
    let end = cursor.min(bytes.len());
    // (opening byte, kind, commas)
    let mut stack: Vec<(usize, u8, usize)> = Vec::new();
    let mut i = 0;
    while i < end {
        let c = bytes[i];
        match c {
            b'/' if bytes.get(i + 1) == Some(&b'/') => {
                while i < end && bytes[i] != b'\n' {
                    i += 1;
                }
                continue;
            }
            b'/' if bytes.get(i + 1) == Some(&b'*') => {
                i += 2;
                while i < end && !(bytes[i] == b'*' && bytes.get(i + 1) == Some(&b'/')) {
                    i += 1;
                }
                i += 2;
                continue;
            }
            b'"' => {
                i += 1;
                while i < end && bytes[i] != b'"' && bytes[i] != b'\n' {
                    if bytes[i] == b'\\' {
                        i += 1;
                    }
                    i += 1;
                }
                if i >= end {
                    // The cursor is inside the string.
                    break;
                }
            }
            b'(' | b'[' | b'{' => stack.push((i, c, 0)),
            b')' | b']' | b'}' => {
                stack.pop();
            }
            b',' => {
                if let Some(top) = stack.last_mut() {
                    top.2 += 1;
                }
            }
            _ => {}
        }
        i += 1;
    }
    // Inside `{ }` (a block or a map) there is no call to help with.
    let top = stack.last()?;
    if top.1 == b'{' {
        return None;
    }
    stack
        .iter()
        .rev()
        .take_while(|e| e.1 != b'{')
        .find(|e| e.1 == b'(')
        .map(|e| (e.0, e.2))
}

/// The callee before the `(` at byte `paren`: its name's byte range and
/// the qualified spelling (`util.twice`, `self.look_at`).
fn callee(text: &str, paren: usize) -> Option<(usize, usize, String)> {
    let before = text[..paren].trim_end();
    let end = before.len();
    let is_word = |c: char| c.is_ascii_alphanumeric() || c == '_';
    let start = before
        .char_indices()
        .rev()
        .take_while(|(_, c)| is_word(*c))
        .last()
        .map(|(i, _)| i)?;
    let name = &before[start..end];
    if name.is_empty() || name.chars().next().is_some_and(|c| c.is_ascii_digit()) {
        return None;
    }
    let qualified = match before[..start].strip_suffix('.') {
        Some(q) => {
            let qs = q
                .char_indices()
                .rev()
                .take_while(|(_, c)| is_word(*c))
                .last()
                .map_or(q.len(), |(i, _)| i);
            format!("{}.{name}", &q[qs..])
        }
        None => name.to_string(),
    };
    Some((start, end, qualified))
}

/// Splits `(a: int, b: [int])` into parameter byte ranges of `label`,
/// whose parameter list starts at byte `open` (the `(`).
fn param_ranges(label: &str, open: usize) -> Vec<(usize, usize)> {
    let bytes = label.as_bytes();
    let mut out = Vec::new();
    let mut depth = 0;
    let mut start = open + 1;
    for (i, &c) in bytes.iter().enumerate().skip(open + 1) {
        match c {
            b'(' | b'[' | b'{' => depth += 1,
            b')' | b']' | b'}' if depth > 0 => depth -= 1,
            b')' => {
                if i > start && !label[start..i].trim().is_empty() {
                    out.push(trimmed(label, start, i));
                }
                return out;
            }
            b',' if depth == 0 => {
                out.push(trimmed(label, start, i));
                start = i + 1;
            }
            _ => {}
        }
    }
    out
}

fn trimmed(s: &str, a: usize, b: usize) -> (usize, usize) {
    let part = &s[a..b];
    let lead = part.len() - part.trim_start().len();
    let trail = part.len() - part.trim_end().len();
    (a + lead, b - trail)
}

/// The signature of a script symbol's `detail` (`fn twice(x: int) -> int`
/// → `twice(x: int) -> int`).
fn signature_label(detail: &str) -> String {
    detail.strip_prefix("fn ").unwrap_or(detail).to_string()
}

/// Signature help for the call around byte `cursor` (cached per text and
/// position).
pub fn signature_help(
    core: &EditorCore,
    doc: &mut ScriptDoc,
    path: &str,
    overrides: &HashMap<String, String>,
    cursor: usize,
) -> Option<SignatureHelp> {
    let h = text_hash(&doc.text);
    if let Some((hh, c, sig)) = &doc.nav.signature
        && *hh == h
        && *c == cursor
    {
        return sig.clone();
    }
    let sig = signature_at(
        core,
        &doc.text,
        path,
        overrides,
        cursor,
        &mut doc.nav.last_index,
    );
    doc.nav.signature = Some((h, cursor, sig.clone()));
    sig
}

/// Signature help for the call around byte `cursor` of `text` (the script
/// at `path`), uncached. `last_index` keeps the last symbol index that
/// indexed anything: while a call is half typed the checker may index
/// nothing, and the previous index still knows the callee.
pub fn signature_at(
    core: &EditorCore,
    text: &str,
    path: &str,
    overrides: &HashMap<String, String>,
    cursor: usize,
    last_index: &mut Option<std::rc::Rc<spark::SymbolIndex>>,
) -> Option<SignatureHelp> {
    let (paren, active) = call_context(text, cursor)?;
    let (start, _, qualified) = callee(text, paren)?;
    let index = core.script_symbols(path, text, overrides);
    let index = if index.occurrences.is_empty() {
        last_index.clone()?
    } else {
        let rc = std::rc::Rc::new(index);
        *last_index = Some(rc.clone());
        rc
    };
    let short = qualified
        .rsplit('.')
        .next()
        .unwrap_or(&qualified)
        .to_string();
    let key = index.at(start).map(|o| o.key.clone()).or_else(|| {
        // A half-typed call the checker could not resolve: by name.
        index
            .symbols
            .values()
            .find(|s| {
                s.name == short
                    && matches!(
                        s.key.kind,
                        spark::SymbolKind::Function | spark::SymbolKind::Method
                    )
            })
            .map(|s| s.key.clone())
    });
    let (label, doc_line) = match &key {
        Some(k) if k.kind.is_engine() => {
            let exact = index
                .symbol(k)
                .map(|s| s.detail.clone())
                .unwrap_or_default();
            match super::completion::api_entry(&k.name)
                .filter(|item| super::completion::same_arity(&item.detail, &exact))
            {
                Some(item) => (format!("{short}{}", item.detail), item.doc),
                // The reference describes another function of that name:
                // the checker's own signature is the right one.
                None if exact.contains('(') => (signature_label(&exact), String::new()),
                None => return None,
            }
        }
        Some(k) => {
            let sym = index.symbol(k)?;
            if !matches!(
                k.kind,
                spark::SymbolKind::Function | spark::SymbolKind::Method
            ) {
                return None;
            }
            let label = signature_label(&sym.detail);
            // `fn V.twice()` shows as `twice()`.
            let label = match label.split_once('(') {
                Some((name, rest)) => format!("{}({rest}", name.rsplit('.').next().unwrap_or(name)),
                None => label,
            };
            (label, String::new())
        }
        None => {
            let item = super::completion::api_entry(&qualified)?;
            (format!("{short}{}", item.detail), item.doc)
        }
    };
    let open = label.find('(')?;
    let params = param_ranges(&label, open);
    Some(SignatureHelp {
        label,
        active: active.min(params.len().saturating_sub(1)),
        params,
        doc: doc_line,
    })
}

/// Draws signature help above the cursor at `pos`.
pub fn signature_popup(ctx: &egui::Context, path: &str, pos: egui::Pos2, sig: &SignatureHelp) {
    egui::Area::new(egui::Id::unique(("signature_help", path)))
        .order(egui::Order::Foreground)
        .pivot(egui::Align2::LEFT_BOTTOM)
        .fixed_pos(pos)
        .interactable(false)
        .show(ctx, |a| {
            egui::Frame::popup(a.style()).inner_margin(6).show(a, |a| {
                a.set_max_width(520.0);
                let mut job = egui::text::LayoutJob::default();
                let font = egui::FontId::monospace(13.0);
                let mut last = 0;
                let active = sig.params.get(sig.active).copied();
                let plain = egui::TextFormat::simple(font.clone(), PALETTE.text_dim);
                let strong = egui::TextFormat {
                    color: PALETTE.accent,
                    underline: egui::Stroke::new(1.0, PALETTE.accent),
                    ..egui::TextFormat::simple(font.clone(), PALETTE.accent)
                };
                if let Some((a0, b0)) = active {
                    job.append(&sig.label[last..a0], 0.0, plain.clone());
                    job.append(&sig.label[a0..b0], 0.0, strong);
                    last = b0;
                }
                job.append(&sig.label[last..], 0.0, plain);
                a.label(job);
                if !sig.doc.is_empty() {
                    a.label(RichText::new(&sig.doc).small().color(PALETTE.text_faint));
                }
            });
        });
}

/// The editor's right-click menu. Returns the navigation request chosen
/// (`at` is the byte offset right-clicked); clipboard and editing entries
/// act directly.
pub fn context_menu(
    m: &mut Ui,
    path: &str,
    at: usize,
    line: usize,
    out: &mut Option<NavRequest>,
    toggle_line: &mut Option<usize>,
    watch: (Option<&str>, &mut Option<String>),
) {
    let ctx = m.ctx().clone();
    let item = |m: &mut Ui, cmd: Command| {
        let shortcut = cmd.shortcut_text(&ctx);
        m.add(egui::Button::new(cmd.label()).shortcut_text(shortcut))
            .clicked()
    };
    if item(m, Command::GoToDefinition) {
        *out = Some(NavRequest::Definition(at));
    }
    if item(m, Command::FindReferences) {
        *out = Some(NavRequest::References(at));
    }
    if item(m, Command::RenameSymbol) {
        *out = Some(NavRequest::Rename(at));
    }
    m.separator();
    let id = super::script_editor::editor_id(path);
    for (label, cmd, viewport) in [
        ("Cut", Command::Cut, egui::ViewportCommand::RequestCut),
        ("Copy", Command::Copy, egui::ViewportCommand::RequestCopy),
        ("Paste", Command::Paste, egui::ViewportCommand::RequestPaste),
    ] {
        if m.add(egui::Button::new(label).shortcut_text(cmd.shortcut_text(&ctx)))
            .clicked()
        {
            ctx.memory_mut(|mem| mem.request_focus(id));
            ctx.send_viewport_cmd(viewport);
        }
    }
    m.separator();
    if item(m, Command::DebugToggleBreakpoint) {
        *toggle_line = Some(line);
    }
    let (expr, add_watch) = watch;
    let label = match expr {
        Some(e) => format!("Add to Watch: {}", super::script_editor::short_label(e, 32)),
        None => "Add to Watch".to_string(),
    };
    if m.add_enabled(expr.is_some(), egui::Button::new(label))
        .on_hover_text("Watch this expression in the Debug panel (live while the game runs, in the selected frame when paused)")
        .on_disabled_hover_text("Select an expression, or right-click a name, to watch it")
        .clicked()
    {
        *add_watch = expr.map(str::to_string);
    }
    if item(m, Command::ToggleComment) {
        ctx.memory_mut(|mem| mem.request_focus(id));
        // Runs after the frame's panels, like its shortcut.
        ctx.data_mut(|d| {
            d.insert_temp(egui::Id::unique("pending_toggle_comment"), path.to_string())
        });
    }
}

/// The Toggle Line Comment chosen in a context menu this frame, if any.
pub fn take_pending_toggle_comment(ctx: &egui::Context) -> Option<String> {
    ctx.data_mut(|d| d.remove_temp::<String>(egui::Id::unique("pending_toggle_comment")))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn call_context_finds_the_innermost_call_and_argument() {
        let t = "print(util.twice(1, f(2), \"a,b\"|";
        let at = t.find('|').unwrap();
        let (p, commas) = call_context(t, at).unwrap();
        assert_eq!(&t[p - 5..p], "twice");
        assert_eq!(commas, 2, "the comma in the string does not count");
        let t = "f(a, [1, 2|";
        let (p, commas) = call_context(t, t.find('|').unwrap()).unwrap();
        assert_eq!(
            (p, commas),
            (1, 1),
            "inside an array: still the call's 2nd argument"
        );
        assert!(call_context("fn f() {\n    x|", 13).is_none());
        assert!(call_context("f(1) |", 5).is_none());
        assert!(call_context("// f(|", 5).is_none());
    }

    #[test]
    fn callees_and_parameters_parse() {
        let t = "    self.look_at(";
        let (a, b, q) = callee(t, t.len() - 1).unwrap();
        assert_eq!((&t[a..b], q.as_str()), ("look_at", "self.look_at"));
        let (_, _, q) = callee("x = twice (", 10).unwrap();
        assert_eq!(q, "twice");
        assert!(callee("x = 3(", 5).is_none());
        let label = "lerp(a: float, b: [int], m: {str: int}) -> float";
        let ps: Vec<&str> = param_ranges(label, 4)
            .into_iter()
            .map(|(a, b)| &label[a..b])
            .collect();
        assert_eq!(ps, ["a: float", "b: [int]", "m: {str: int}"]);
        assert!(param_ranges("f()", 1).is_empty());
        assert_eq!(
            signature_label("fn twice(x: int) -> int"),
            "twice(x: int) -> int"
        );
    }
}
