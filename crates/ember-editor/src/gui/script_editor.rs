//! The Spark code editor: one dock tab per open script.
//!
//! It highlights with the real Spark lexer (so colours always agree with
//! the compiler), shows line numbers and error markers in a gutter,
//! underlines the exact text of each error and warning (hover it for the
//! message and its "did you mean" help, see [`super::script_diagnostics`]),
//! lists diagnostics in a fixed strip (clicking one jumps to it, and a
//! misspelt name has a one-click fix), auto-indents,
//! converts tabs to spaces, has a find & replace bar (see [`super::find`])
//! and type-aware completion (see [`super::completion`]), and never silently
//! loses work: files changed on disk reload automatically when there are no
//! local edits and raise a conflict banner when there are.
//!
//! The gutter is also the debugger's: clicking it toggles a breakpoint
//! (saved with the project, see `core::debugger`), and while a script is
//! paused the line it stopped at is highlighted. Breakpoints shown in a
//! buffer follow its edits; the saved ones stay relative to the file on
//! disk (the code the game runs) and take the buffer's positions on save,
//! so discarding edits never leaves them moved.

use std::collections::HashMap;
use std::sync::Arc;
use std::time::{Duration, SystemTime};

use egui::text::{CCursor, CCursorRange, LayoutJob, TextFormat};
use egui::{Color32, FontId, RichText, TextBuffer, Ui};
use ember_runtime::core::assets::AssetSource;
use spark::lexer::{TokenKind, tokenize};

use super::find::{self, FindRequest, FindState};
use super::icons;
use super::script_diagnostics as diag;
use super::state::{ScriptDoc, Tab, UiState};
use super::theme::PALETTE;
use super::widgets;
use crate::core::debugger::shift_breakpoints;
use crate::core::{EditorCore, EditorError};

/// Code colours.
mod syntax {
    use egui::Color32;
    pub const KEYWORD: Color32 = Color32::from_rgb(0xc6, 0x8a, 0xe6);
    pub const TYPE: Color32 = Color32::from_rgb(0x5f, 0xc4, 0xc0);
    pub const FUNCTION: Color32 = Color32::from_rgb(0x82, 0xaa, 0xf0);
    pub const HOOK: Color32 = Color32::from_rgb(0xf2, 0xa4, 0x5a);
    pub const STRING: Color32 = Color32::from_rgb(0x9c, 0xcc, 0x7a);
    pub const NUMBER: Color32 = Color32::from_rgb(0xe8, 0xb4, 0x6a);
    pub const COMMENT: Color32 = Color32::from_rgb(0x6e, 0x75, 0x80);
    pub const PUNCT: Color32 = Color32::from_rgb(0xa8, 0xae, 0xb8);
    pub const TEXT: Color32 = Color32::from_rgb(0xdc, 0xdf, 0xe4);
    pub const SELF_KW: Color32 = Color32::from_rgb(0xe0, 0x6c, 0x75);
}

const TYPE_NAMES: &[&str] = &[
    "unit", "bool", "int", "float", "str", "vec2", "vec3", "quat", "entity",
];

fn is_hook(name: &str) -> bool {
    name.starts_with("on_")
}

/// Background of find matches.
const MATCH_BG: Color32 = Color32::from_rgba_premultiplied(0x55, 0x31, 0x0e, 90);
/// Background of the current find match.
const CURRENT_MATCH_BG: Color32 = Color32::from_rgba_premultiplied(0xc2, 0x6e, 0x1f, 200);

/// Builds a syntax-highlighted layout job for Spark source. `marks` are byte
/// ranges to highlight (find matches); `current` is drawn more strongly.
pub fn highlight(
    source: &str,
    font: FontId,
    marks: &[(usize, usize)],
    current: Option<(usize, usize)>,
) -> LayoutJob {
    let (tokens, _) = tokenize(source);
    let mut job = LayoutJob::default();
    let fmt = |color: Color32| TextFormat::simple(font.clone(), color);
    let mut pos = 0usize;
    let mut prev_kind: Option<&TokenKind> = None;
    let len = source.len();
    let push = |job: &mut LayoutJob, from: usize, to: usize, color: Color32| {
        if from >= to || to > len || !source.is_char_boundary(from) || !source.is_char_boundary(to)
        {
            return;
        }
        // Split around find marks (sorted and disjoint): only the marks
        // overlapping `from..to` are visited, so highlighting stays linear
        // in tokens + matches.
        let mut cur = from;
        let first = marks.partition_point(|&(_, me)| me <= from);
        for &(ms, me) in marks[first..].iter().take_while(|&&(ms, _)| ms < to) {
            let (s, e) = (ms.max(cur), me.min(to));
            if s >= e || !source.is_char_boundary(s) || !source.is_char_boundary(e) {
                continue;
            }
            if cur < s {
                job.append(&source[cur..s], 0.0, fmt(color));
            }
            let mut f = fmt(color);
            f.background = if current == Some((ms, me)) {
                CURRENT_MATCH_BG
            } else {
                MATCH_BG
            };
            job.append(&source[s..e], 0.0, f);
            cur = e;
        }
        if cur < to {
            job.append(&source[cur..to], 0.0, fmt(color));
        }
    };
    for (i, t) in tokens.iter().enumerate() {
        let (s, e) = (t.span.start as usize, t.span.end as usize);
        if matches!(t.kind, TokenKind::Eof) {
            break;
        }
        if s > pos {
            // Gaps hold whitespace and comments.
            let gap = &source[pos.min(len)..s.min(len)];
            let color = if gap.trim().is_empty() {
                syntax::TEXT
            } else {
                syntax::COMMENT
            };
            push(&mut job, pos, s, color);
        }
        if matches!(t.kind, TokenKind::Newline) {
            push(&mut job, s.max(pos), e, syntax::TEXT);
            pos = e.max(pos);
            prev_kind = Some(&t.kind);
            continue;
        }
        let next_is_call = tokens
            .get(i + 1)
            .is_some_and(|n| matches!(n.kind, TokenKind::LParen));
        let color = match &t.kind {
            TokenKind::Int(_) | TokenKind::Float(_) => syntax::NUMBER,
            TokenKind::Str(_) => syntax::STRING,
            TokenKind::SelfKw => syntax::SELF_KW,
            TokenKind::True | TokenKind::False => syntax::NUMBER,
            TokenKind::Ident(name) => {
                if TYPE_NAMES.contains(&name.as_str()) {
                    syntax::TYPE
                } else if matches!(prev_kind, Some(TokenKind::Fn)) && is_hook(name) {
                    syntax::HOOK
                } else if matches!(prev_kind, Some(TokenKind::Fn)) || next_is_call {
                    syntax::FUNCTION
                } else {
                    syntax::TEXT
                }
            }
            k if TokenKind::keyword(&k.describe().replace('`', "")).is_some() => syntax::KEYWORD,
            TokenKind::Fn
            | TokenKind::Let
            | TokenKind::Var
            | TokenKind::Export
            | TokenKind::If
            | TokenKind::Else
            | TokenKind::While
            | TokenKind::For
            | TokenKind::In
            | TokenKind::Return
            | TokenKind::Break
            | TokenKind::Continue
            | TokenKind::And
            | TokenKind::Or
            | TokenKind::Not => syntax::KEYWORD,
            _ => syntax::PUNCT,
        };
        push(&mut job, s.max(pos), e, color);
        pos = e.max(pos);
        prev_kind = Some(&t.kind);
    }
    if pos < len {
        let rest = &source[pos..];
        let color = if rest.trim().is_empty() {
            syntax::TEXT
        } else {
            syntax::COMMENT
        };
        push(&mut job, pos, len, color);
    }
    job
}

fn mtime(core: &EditorCore, path: &str) -> Option<SystemTime> {
    std::fs::metadata(core.project_dir.join(path))
        .and_then(|m| m.modified())
        .ok()
}

/// The 1-based line of the cursor in an open script's editor.
pub fn cursor_line(ctx: &egui::Context, ui: &UiState, path: &str) -> Option<usize> {
    let doc = ui.scripts.get(path)?;
    let state = egui::TextEdit::load_state(ctx, editor_id(path))?;
    let index = state.cursor.char_range()?.primary.index.0;
    Some(line_of(&doc.text, byte_index(&doc.text, index)))
}

/// The 1-based line containing byte offset `byte`.
fn line_of(text: &str, byte: usize) -> usize {
    text[..byte.min(text.len())].matches('\n').count() + 1
}

/// The line under a vertical position, given the top of every line
/// (ascending, from [`line_tops`]) and the bottom of the last row; the
/// inverse of looking a line's top up in `tops`.
fn gutter_line(y: f32, tops: &[f32], bottom: f32) -> Option<usize> {
    if tops.first().is_none_or(|t| y < *t) || y >= bottom {
        return None;
    }
    Some(tops.partition_point(|t| *t <= y))
}

/// Opens a script tab (loading it if needed) and optionally moves the
/// cursor to (line, column).
pub fn open_at(core: &mut EditorCore, ui: &mut UiState, path: &str, goto: Option<(usize, usize)>) {
    if !load(core, ui, path) {
        return;
    }
    if let Some(doc) = ui.scripts.get_mut(path) {
        doc.goto = goto.or(doc.goto);
    }
    ui.open_tab(Tab::Script(path.to_string()));
}

/// Loads a script's document from disk unless it is loaded already,
/// without opening or focusing a tab. Returns whether it is loaded.
fn load(core: &EditorCore, ui: &mut UiState, path: &str) -> bool {
    if ui.scripts.contains_key(path) {
        return true;
    }
    match core.assets.read_string(path) {
        Ok(text) => {
            let doc = ScriptDoc {
                saved: text.clone(),
                text,
                disk_mtime: mtime(core, path),
                ..Default::default()
            };
            ui.scripts.insert(path.to_string(), doc);
            true
        }
        Err(e) => {
            ui.error(format!("Cannot open {path}: {e}"));
            false
        }
    }
}

/// Closes a script tab right away, after the close dialog's Save or Don't
/// save: the document is dropped and the tab leaves the dock in the same
/// frame, so nothing reloads the file into a tab the user just closed.
pub fn close(core: &mut EditorCore, ui: &mut UiState, path: &str, save_first: bool) {
    if save_first {
        save(core, ui, path);
        if ui.scripts.get(path).is_some_and(ScriptDoc::dirty) {
            // The save failed (and said why): keep the work open.
            return;
        }
    }
    ui.scripts.remove(path);
    ui.close_tab_now(&Tab::Script(path.to_string()));
}

/// Opens a script tab.
pub fn open(core: &mut EditorCore, ui: &mut UiState, path: &str) {
    open_at(core, ui, path, None);
}

/// Brings a document's derived state up to date with its text: the
/// diagnostics, and the breakpoints shown for it (they follow edits, and
/// pick up changes of the saved breakpoints made elsewhere — the Debug
/// panel, RPC). Cheap when nothing changed: no copies, one comparison.
pub fn refresh_doc(core: &EditorCore, path: &str, doc: &mut ScriptDoc) {
    if doc.text != doc.last_checked {
        doc.breakpoints = shift_breakpoints(&doc.last_checked, &doc.text, &doc.breakpoints);
        (doc.diagnostics, doc.code_lines) = core.check_script_lines(path, &doc.text);
        doc.last_checked = doc.text.clone();
    }
    let generation = core.breakpoint_generation();
    if doc.bp_generation != Some(generation) {
        doc.bp_generation = Some(generation);
        // The saved breakpoints are relative to the saved text.
        doc.breakpoints = shift_breakpoints(&doc.saved, &doc.text, &core.breakpoints_in(path));
    }
}

/// A breakpoint at `line` cannot stop: the script compiles and the line
/// has no code (when it does not compile, nothing is known).
fn unverified(code_lines: Option<&std::collections::BTreeSet<u32>>, line: u32) -> bool {
    code_lines.is_some_and(|c| !c.contains(&line))
}

/// Replaces a document's text with the file's new content from disk
/// (reload, external change): the saved breakpoints move with the change
/// and the document shows them again.
fn take_disk_text(core: &mut EditorCore, path: &str, doc: &mut ScriptDoc, text: String) {
    core.rebase_breakpoints(path, &doc.saved, &text);
    doc.text = text.clone();
    doc.saved = text;
    doc.bp_generation = None;
}

/// Saves a script document (compiling it; saving with errors is allowed
/// and reported). The breakpoints shown for the buffer become the saved
/// ones. A file that changed on disk since the document was loaded or
/// saved is not replaced: the tab raises its conflict banner (Reload from
/// disk / Keep my version) instead, and saving again after "Keep my
/// version" replaces the file.
pub fn save(core: &mut EditorCore, ui: &mut UiState, path: &str) {
    let Some(doc) = ui.scripts.get_mut(path) else {
        return;
    };
    refresh_doc(core, path, doc);
    let text = doc.text.clone();
    let shown: Vec<u32> = doc.breakpoints.iter().copied().collect();
    let r = core.save_script_buffer(path, &text, true, &doc.saved);
    if let Err(EditorError::Conflict(_)) = &r {
        if !doc.conflict {
            // As if the disk check had noticed it: the saved breakpoints
            // follow the file, the buffer keeps its own.
            if let Ok(disk) = core.assets.read_string(path) {
                core.rebase_breakpoints(path, &doc.saved, &disk);
            }
            doc.bp_generation = Some(core.breakpoint_generation());
            doc.disk_mtime = mtime(core, path);
            doc.conflict = true;
        }
        ui.toast(
            ember_runtime::LogLevel::Warn,
            format!(
                "{path} changed on disk after you opened it, so it was not saved: choose Reload from disk or Keep my version in its tab"
            ),
        );
        return;
    }
    let playing = core.is_playing();
    // Paused on a breakpoint or error: the new code takes over when the
    // game continues, before the rest of the frame runs.
    let paused = core.is_debug_paused();
    if let Some(diags) = ui.report(r, |d| {
        if d.iter().any(|d| d.is_error()) {
            format!("Saved {path} with {}", diag::summary(d))
        } else {
            format!(
                "Saved {path}{}",
                if paused {
                    " (applies when you continue)"
                } else if playing {
                    " (hot reloaded)"
                } else {
                    ""
                }
            )
        }
    }) && let Some(doc) = ui.scripts.get_mut(path)
    {
        doc.saved = text;
        // A save that compiles reports nothing; keep the live warnings.
        if !diags.is_empty() {
            doc.diagnostics = diags;
        }
        doc.conflict = false;
        doc.disk_mtime = mtime(core, path);
        if let Err(e) = core.set_breakpoints(path, &shown) {
            ui.error(format!("Breakpoints of {path}: {e}"));
        } else if let Some(doc) = ui.scripts.get_mut(path) {
            doc.bp_generation = None;
        }
    }
}

/// "Keep my version" in a conflict banner: the buffer now builds on the
/// file's current version, so the next save replaces it (the user chose
/// so); until then nothing is written.
pub fn keep_my_version(core: &EditorCore, ui: &mut UiState, path: &str) {
    let Some(doc) = ui.scripts.get_mut(path) else {
        return;
    };
    if let Ok(disk) = core.assets.read_string(path) {
        doc.saved = disk;
    }
    doc.disk_mtime = mtime(core, path);
    doc.conflict = false;
}

/// Checks open documents against the files on disk: clean documents reload,
/// edited ones are flagged as conflicts. Saved breakpoints follow the
/// change on disk either way. Called about once a second.
pub fn sync_with_disk(core: &mut EditorCore, ui: &mut UiState) {
    let mut reloaded = Vec::new();
    for (path, doc) in ui.scripts.iter_mut() {
        let now = mtime(core, path);
        if now.is_none() || now == doc.disk_mtime {
            continue;
        }
        let Ok(text) = core.assets.read_string(path) else {
            continue;
        };
        doc.disk_mtime = now;
        if text == doc.saved {
            continue;
        }
        if doc.dirty() {
            // The buffer keeps its own breakpoint positions until the user
            // picks a version.
            core.rebase_breakpoints(path, &doc.saved, &text);
            doc.bp_generation = Some(core.breakpoint_generation());
            doc.conflict = true;
        } else {
            take_disk_text(core, path, doc, text);
            reloaded.push(path.clone());
        }
    }
    for p in reloaded {
        ui.status(format!("Reloaded {p} (changed on disk)"));
    }
}

/// Unsaved script documents.
pub fn dirty_scripts(ui: &UiState) -> Vec<String> {
    ui.scripts
        .iter()
        .filter(|(_, d)| d.dirty())
        .map(|(p, _)| p.clone())
        .collect()
}

/// Closes a script tab like its close button does (Ctrl+W): a document
/// with unsaved edits asks first, a clean one closes now.
pub fn request_close(ui: &mut UiState, path: &str) {
    if ui.scripts.get(path).is_some_and(|d| d.dirty()) {
        ui.dialog = Some(super::state::Dialog::CloseScript(path.to_string()));
        return;
    }
    // The document is dropped with the tab (`UiState::apply_tab_requests`).
    ui.tab_close_requests.push(Tab::Script(path.to_string()));
}

/// Toggles `// ` line comments on the lines touched by the char range
/// `a..b`: comments them all unless they already all are. Returns the new
/// text and the adjusted range.
pub fn toggle_comment(text: &str, a: usize, b: usize) -> (String, usize, usize) {
    let ba = byte_index(text, a);
    let bb = byte_index(text, b);
    let start = text[..ba].rfind('\n').map_or(0, |p| p + 1);
    let end = text[bb..].find('\n').map_or(text.len(), |p| bb + p);
    let block = &text[start..end];
    let lines: Vec<&str> = block.split('\n').collect();
    let all_commented = lines
        .iter()
        .filter(|l| !l.trim().is_empty())
        .all(|l| l.trim_start().starts_with("//"));
    let indent = lines
        .iter()
        .filter(|l| !l.trim().is_empty())
        .map(|l| l.len() - l.trim_start().len())
        .min()
        .unwrap_or(0);
    let mut delta_first: isize = 0;
    let mut delta_total: isize = 0;
    let new_lines: Vec<String> = lines
        .iter()
        .enumerate()
        .map(|(i, l)| {
            if l.trim().is_empty() {
                return l.to_string();
            }
            let out = if all_commented {
                let pos = l.find("//").unwrap_or(0);
                let mut s = l.to_string();
                let remove = if l[pos..].starts_with("// ") { 3 } else { 2 };
                s.replace_range(pos..pos + remove, "");
                s
            } else {
                let mut s = l.to_string();
                s.insert_str(indent.min(l.len()), "// ");
                s
            };
            let d = out.chars().count() as isize - l.chars().count() as isize;
            if i == 0 {
                delta_first = d;
            }
            delta_total += d;
            out
        })
        .collect();
    let new_block = new_lines.join("\n");
    let new_text = format!("{}{}{}", &text[..start], new_block, &text[end..]);
    let na = (a as isize + delta_first).max(char_index(text, start) as isize) as usize;
    let nb = (b as isize + delta_total).max(na as isize) as usize;
    (new_text, na, nb)
}

/// Byte offset of 1-based (line, col) in `text`.
pub fn offset_of(text: &str, line: usize, col: usize) -> usize {
    let mut off = 0;
    for (i, l) in text.split_inclusive('\n').enumerate() {
        if i + 1 == line {
            let l_trim = l.trim_end_matches('\n');
            let mut c = 0;
            for (n, (bi, _)) in l_trim.char_indices().enumerate() {
                if n + 1 == col {
                    return off + bi;
                }
                c = bi + l_trim[bi..].chars().next().map_or(0, char::len_utf8);
            }
            return off + c.min(l_trim.len());
        }
        off += l.len();
    }
    text.len()
}

fn char_index(text: &str, byte: usize) -> usize {
    text[..byte.min(text.len())].chars().count()
}

fn byte_index(text: &str, chars: usize) -> usize {
    text.char_indices()
        .nth(chars)
        .map_or(text.len(), |(b, _)| b)
}

/// Applies editor conveniences after an edit: tabs become four spaces,
/// a new line copies the previous indentation (plus one level after `{`),
/// and `}` typed on a blank line dedents. Returns the new cursor (chars).
pub fn post_edit(before: &str, text: &mut String, cursor: usize) -> usize {
    let mut cursor = cursor;
    // Tabs → spaces.
    if text.contains('\t') {
        let cb = byte_index(text, cursor);
        let tabs_before = text[..cb].matches('\t').count();
        *text = text.replace('\t', "    ");
        cursor += tabs_before * 3;
    }
    let inserted = text.chars().count() as isize - before.chars().count() as isize;
    if inserted != 1 || cursor == 0 {
        return cursor;
    }
    let cb = byte_index(text, cursor);
    let typed = text[..cb].chars().last();
    match typed {
        Some('\n') => {
            let line_start = text[..cb - 1].rfind('\n').map_or(0, |p| p + 1);
            let prev_line = &text[line_start..cb - 1];
            let mut indent: String = prev_line.chars().take_while(|c| *c == ' ').collect();
            if prev_line.trim_end().ends_with('{') {
                indent.push_str("    ");
            }
            if !indent.is_empty() {
                text.insert_str(cb, &indent);
                cursor += indent.chars().count();
            }
        }
        Some('}') => {
            let line_start = text[..cb - 1].rfind('\n').map_or(0, |p| p + 1);
            let before_brace = &text[line_start..cb - 1];
            if !before_brace.is_empty() && before_brace.chars().all(|c| c == ' ') {
                let remove = before_brace.len().min(4);
                text.replace_range(cb - 1 - remove..cb - 1, "");
                cursor -= remove;
            }
        }
        _ => {}
    }
    cursor
}

/// Does Enter accept the highlighted completion (`label`) rather than
/// insert a newline? Two groups of users want opposite things: people from
/// VS Code or Rider type a few letters and press Enter to take the
/// suggestion, while others finish a word and press Enter for a new line.
/// The rule serves both:
///
/// * after picking an item with the arrow keys, Enter accepts it;
/// * Enter accepts when the typed `partial` is a strict prefix of the
///   item's name (case-insensitive), so there is something left to
///   complete;
/// * Enter is a newline when the word is already complete (equal to the
///   item), when nothing was typed (a list that popped up after `.` or
///   Ctrl+Space), or when the item only matched loosely (not a prefix).
///
/// Tab always accepts. Neither key accepts when text was typed earlier in
/// the same frame ([`text_before_key`]): the list then describes the word
/// before those letters.
pub fn enter_accepts(partial: &str, label: &str, navigated: bool) -> bool {
    if navigated {
        return true;
    }
    let name: String = label
        .chars()
        .take_while(|c| c.is_alphanumeric() || *c == '_')
        .collect();
    !partial.is_empty()
        && partial.chars().count() < name.chars().count()
        && name.to_lowercase().starts_with(&partial.to_lowercase())
}

/// Did this frame's events type text before pressing `key`? egui hands a
/// frame's events over together, so a fast typist's last letter and Enter
/// can arrive in one frame, before the document holds that letter.
pub fn text_before_key(events: &[egui::Event], key: egui::Key) -> bool {
    let mut typed = false;
    for e in events {
        match e {
            egui::Event::Text(t) if !t.is_empty() => typed = true,
            egui::Event::Key {
                key: k,
                pressed: true,
                ..
            } if *k == key => return typed,
            _ => {}
        }
    }
    false
}

/// Takes the text typed before the frame's first Enter or Tab press out of
/// `events`, when only plain typing precedes that key (other edits, such as
/// Backspace or a paste, must keep their order and stay with the text
/// widget). `None` when there is nothing to take.
pub fn take_text_before_confirm(events: &mut Vec<egui::Event>) -> Option<String> {
    use egui::{Event, Key};
    let k = events.iter().position(|e| {
        matches!(
            e,
            Event::Key {
                key: Key::Enter | Key::Tab,
                pressed: true,
                ..
            }
        )
    })?;
    let mut typed = String::new();
    for e in &events[..k] {
        match e {
            Event::Text(t) => typed.push_str(t),
            // Letter keys arrive next to their text and edit nothing.
            Event::Key { key, modifiers, .. }
                if !modifiers.command
                    && !modifiers.ctrl
                    && !matches!(
                        key,
                        Key::Backspace
                            | Key::Delete
                            | Key::ArrowLeft
                            | Key::ArrowRight
                            | Key::ArrowUp
                            | Key::ArrowDown
                            | Key::Home
                            | Key::End
                            | Key::PageUp
                            | Key::PageDown
                            | Key::Escape
                    ) => {}
            Event::PointerMoved(_) | Event::ModifiersChanged(_) => {}
            _ => return None,
        }
    }
    if typed.is_empty() || typed.contains(['\n', '\r']) {
        return None;
    }
    let mut i = 0;
    events.retain(|e| {
        let keep = i >= k || !matches!(e, Event::Text(_));
        i += 1;
        keep
    });
    Some(typed)
}

/// Draws one script tab.
pub fn show(u: &mut Ui, core: &mut EditorCore, ui: &mut UiState, path: &str) {
    if !ui.scripts.contains_key(path) {
        // The tab survived a restart (saved layout): load the document. It
        // is only loaded: opening the tab here would bring back a tab that
        // is being closed.
        if !load(core, ui, path) {
            widgets::empty_state(u, icons::WARNING, "Script not found", path);
            return;
        }
    }
    let mut do_save = false;
    let mut status_after: Option<String> = None;
    let mut reload = false;
    let mut keep_mine = false;
    {
        let doc = ui.scripts.get_mut(path).expect("document loaded");
        // Live diagnostics and breakpoint positions.
        refresh_doc(core, path, doc);
        // Toolbar.
        u.horizontal(|u| {
            u.label(RichText::new(icons::FILE_CODE).color(PALETTE.text_dim));
            u.label(RichText::new(path).monospace().color(PALETTE.text_dim));
            if doc.dirty() {
                u.label(RichText::new("● unsaved").color(PALETTE.accent).small());
            }
            u.with_layout(egui::Layout::right_to_left(egui::Align::Center), |u| {
                if widgets::icon_text_button(u, icons::FLOPPY_DISK, "Save")
                    .on_hover_text(super::commands::Command::Save.tip(u.ctx(), "Save and compile"))
                    .clicked()
                {
                    do_save = true;
                }
                if widgets::icon_button(
                    u,
                    icons::MAGNIFYING_GLASS,
                    &format!(
                        "{} · {}",
                        super::commands::Command::Find.tip(u.ctx(), "Find"),
                        super::commands::Command::Replace.tip(u.ctx(), "Replace")
                    ),
                )
                .clicked()
                {
                    if doc.find.is_some() {
                        doc.find = None;
                    } else {
                        doc.find_request = Some(FindRequest::Find);
                    }
                }
                let summary = diag::summary(&doc.diagnostics);
                match diag::counts(&doc.diagnostics) {
                    (0, 0) => u.label(
                        RichText::new(format!("{} {summary}", icons::CHECK_CIRCLE))
                            .color(PALETTE.success),
                    ),
                    (0, _) => u.label(
                        RichText::new(format!("{} {summary}", icons::WARNING))
                            .color(PALETTE.warning),
                    ),
                    _ => u.label(
                        RichText::new(format!("{} {summary}", icons::WARNING_CIRCLE))
                            .color(PALETTE.error),
                    ),
                };
            });
        });
        if doc.conflict {
            egui::Frame::new()
                .fill(PALETTE.accent_bg)
                .inner_margin(egui::Margin::symmetric(8, 4))
                .corner_radius(4)
                .show(u, |u| {
                    u.horizontal(|u| {
                        u.label(format!(
                            "{}  This file changed on disk and you have unsaved edits.",
                            icons::WARNING
                        ));
                        if u.button("Reload from disk").clicked() {
                            reload = true;
                        }
                        if u
                            .button("Keep my version")
                            .on_hover_text(
                                "Keep editing your version; saving it then replaces the file on disk",
                            )
                            .clicked()
                        {
                            keep_mine = true;
                        }
                    });
                });
        }
    }
    if reload
        && let Ok(text) = core.assets.read_string(path)
        && let Some(doc) = ui.scripts.get_mut(path)
    {
        // The saved breakpoints already follow the disk version.
        doc.text = text.clone();
        doc.saved = text;
        doc.bp_generation = None;
        doc.conflict = false;
    }
    if keep_mine {
        keep_my_version(core, ui, path);
    }

    let editor_id = editor_id(path);
    // Saving from the keyboard is the keymap's Save command (it saves the
    // focused script), so a remapped Save works here too.
    let has_focus = u.ctx().memory(|m| m.has_focus(editor_id));
    if has_focus {
        ui.debug.last_script = Some(path.to_string());
    }
    let mut toggle_line: Option<usize> = None;
    // This document, and the others' text (unsaved buffers stand in for
    // their files when completion resolves an `import`).
    let mut this = None;
    let mut others: Vec<(&str, &str)> = Vec::new();
    for (p, d) in ui.scripts.iter_mut() {
        if p == path {
            this = Some(d);
        } else {
            others.push((p.as_str(), d.text.as_str()));
        }
    }
    let doc = this.expect("document loaded");
    // Debugger marks: breakpoints and, while paused, the execution line
    // (the running code is the saved text; unsaved edits move it).
    let breakpoints = doc.breakpoints.clone();
    let code_lines = doc.code_lines.clone();
    let mut exec = super::debugger::exec_marks(core.debug_pause().as_ref(), ui.debug.frame, path);
    if doc.dirty() && (exec.current.is_some() || exec.selected.is_some()) {
        let map = |l: Option<u32>| {
            l.and_then(|l| {
                shift_breakpoints(&doc.saved, &doc.text, &std::iter::once(l).collect())
                    .first()
                    .copied()
            })
        };
        exec.current = map(exec.current);
        exec.selected = map(exec.selected);
    }
    // Letters typed before Enter or Tab in this same frame reach the
    // document first, so the completion rule and the newline below see the
    // finished word (and the letters land before the newline, not after).
    let mut flushed = false;
    if has_focus
        && let Some(typed) = u.input_mut(|i| take_text_before_confirm(&mut i.events))
        && let Some(mut state) = egui::TextEdit::load_state(u.ctx(), editor_id)
        && let Some(r) = state.cursor.char_range()
    {
        let (a, b) = (
            r.primary.index.0.min(r.secondary.index.0),
            r.primary.index.0.max(r.secondary.index.0),
        );
        let (ba, bb) = (byte_index(&doc.text, a), byte_index(&doc.text, b));
        doc.text.replace_range(ba..bb, &typed);
        flushed = true;
        let nc = a + typed.chars().count();
        state
            .cursor
            .set_char_range(Some(CCursorRange::one(CCursor::new(nc))));
        state.store(u.ctx(), editor_id);
    }
    let cursor_state = egui::TextEdit::load_state(u.ctx(), editor_id)
        .and_then(|s| s.cursor.char_range())
        .map(|r| {
            (
                byte_index(&doc.text, r.primary.index.0.min(r.secondary.index.0)),
                byte_index(&doc.text, r.primary.index.0.max(r.secondary.index.0)),
                byte_index(&doc.text, r.primary.index.0),
            )
        });
    // Ctrl+F / Ctrl+H (editor commands) open the bar, pre-filled with the
    // selected text.
    if let Some(req) = doc.find_request.take() {
        let selection = cursor_state.map(|(a, b, _)| doc.text[a..b].to_string());
        doc.find = Some(FindState::open(doc.find.take(), req, selection.as_deref()));
        doc.focus_find = true;
    }
    if has_focus
        && doc.completion.is_none()
        && doc.find.is_some()
        && u.input(|i| i.key_pressed(egui::Key::Escape))
    {
        doc.find = None;
    }
    let bar = find_bar(u, doc, editor_id, cursor_state.map_or(0, |c| c.2));
    if let Some(msg) = bar.message {
        status_after = Some(msg);
    }
    let (marks, current) = (bar.marks, bar.current);

    // Diagnostics strip (fixed height so the code never jumps).
    let strip_h = 64.0;
    let avail = u.available_height();
    let code_h = (avail - strip_h - 8.0).max(80.0);

    let font = FontId::monospace(13.0);
    let row_h = u.fonts_mut(|f| f.row_height(&font));
    // The diagnostics belong to the text last checked; the buffer is edited
    // below, so keep a copy (ranges that no longer fit are skipped).
    let diagnostics = doc.diagnostics.clone();
    let error_lines = diag::by_line(&diagnostics);
    let goto = doc.goto.take();
    let select = doc
        .select
        .take()
        .filter(|&(a, b)| a <= b && b <= doc.text.len())
        .filter(|&(a, b)| doc.text.is_char_boundary(a) && doc.text.is_char_boundary(b));

    // Completion list navigation (before the text widget sees the keys).
    let mut force_complete = false;
    let mut accept: Option<super::completion::Item> = None;
    if has_focus {
        if u.input_mut(|i| {
            i.consume_shortcut(&egui::KeyboardShortcut::new(
                egui::Modifiers::COMMAND,
                egui::Key::Space,
            ))
        }) {
            force_complete = true;
        }
        if let Some((items, index)) = &mut doc.completion {
            let n = items.len();
            let partial = cursor_state
                .map(|c| super::completion::word_at(&doc.text, c.2).2)
                .unwrap_or_default();
            // Text typed earlier in this same frame (a fast typist on a
            // busy frame) has not reached the document yet: `partial` and
            // the list are stale, so Enter and Tab are left to the text
            // (accepting would complete the old word and then append the
            // new letters, `retur` + `n` giving `returnn`).
            let (stale_enter, stale_tab) = u.input(|i| {
                (
                    text_before_key(&i.events, egui::Key::Enter),
                    text_before_key(&i.events, egui::Key::Tab),
                )
            });
            let enter_ok = !stale_enter
                && items
                    .get(*index)
                    .is_some_and(|it| enter_accepts(&partial, &it.label, doc.completion_nav));
            let (down, up, enter, tab, esc) = u.input_mut(|i| {
                (
                    i.consume_key(egui::Modifiers::NONE, egui::Key::ArrowDown),
                    i.consume_key(egui::Modifiers::NONE, egui::Key::ArrowUp),
                    // Enter belongs to the list only when it completes
                    // something (see `enter_accepts`); otherwise it stays a
                    // newline.
                    enter_ok && i.consume_key(egui::Modifiers::NONE, egui::Key::Enter),
                    !stale_tab && i.consume_key(egui::Modifiers::NONE, egui::Key::Tab),
                    i.consume_key(egui::Modifiers::NONE, egui::Key::Escape),
                )
            });
            let typed_enter = (!enter && u.input(|i| i.key_pressed(egui::Key::Enter)))
                || (stale_tab && u.input(|i| i.key_pressed(egui::Key::Tab)));
            if (down || up) && n > 0 {
                doc.completion_nav = true;
            }
            if down && n > 0 {
                *index = (*index + 1) % n;
            }
            if up && n > 0 {
                *index = (*index + n - 1) % n;
            }
            // After letters typed in this frame the list was built for the
            // word before them: Tab takes the item only if it still fits.
            let tab_key = tab;
            let tab = tab
                && (!flushed
                    || items.get(*index).is_some_and(|it| {
                        it.label.to_lowercase().starts_with(&partial.to_lowercase())
                    }));
            if (enter || tab) && n > 0 {
                accept = items.get(*index).cloned();
            }
            if esc || enter || tab_key || typed_enter {
                doc.completion = None;
            }
        }
    }
    if let Some(item) = accept
        && let Some(mut state) = egui::TextEdit::load_state(u.ctx(), editor_id)
        && let Some(r) = state.cursor.char_range()
    {
        let cur = byte_index(&doc.text, r.primary.index.0);
        let (start, _, _) = super::completion::word_at(&doc.text, cur);
        doc.text.replace_range(start..cur, &item.insert);
        let nc = char_index(&doc.text, start) + item.insert.chars().count();
        state
            .cursor
            .set_char_range(Some(CCursorRange::one(CCursor::new(nc))));
        state.store(u.ctx(), editor_id);
    }
    // Ctrl+/ toggles `//` comments on the selected lines.
    if has_focus
        && u.input_mut(|i| {
            i.consume_shortcut(&egui::KeyboardShortcut::new(
                egui::Modifiers::COMMAND,
                egui::Key::Slash,
            ))
        })
        && let Some(mut state) = egui::TextEdit::load_state(u.ctx(), editor_id)
        && let Some(r) = state.cursor.char_range()
    {
        let (a, b) = (
            r.primary.index.0.min(r.secondary.index.0),
            r.primary.index.0.max(r.secondary.index.0),
        );
        let (text, na, nb) = toggle_comment(&doc.text, a, b);
        doc.text = text;
        state
            .cursor
            .set_char_range(Some(CCursorRange::two(CCursor::new(na), CCursor::new(nb))));
        state.store(u.ctx(), editor_id);
    }
    // Enter inserts a newline with the current line's indentation (one level
    // more after `{`). Handled here, before the text widget sees the key, so
    // it works however fast the keys arrive.
    if has_focus
        && u.input_mut(|i| i.consume_key(egui::Modifiers::NONE, egui::Key::Enter))
        && let Some(mut state) = egui::TextEdit::load_state(u.ctx(), editor_id)
        && let Some(r) = state.cursor.char_range()
    {
        let (a, b) = (
            r.primary.index.0.min(r.secondary.index.0),
            r.primary.index.0.max(r.secondary.index.0),
        );
        let (ba, bb) = (byte_index(&doc.text, a), byte_index(&doc.text, b));
        let line_start = doc.text[..ba].rfind('\n').map_or(0, |p| p + 1);
        let prev = &doc.text[line_start..ba];
        let mut indent: String = prev.chars().take_while(|c| *c == ' ').collect();
        if prev.trim_end().ends_with('{') {
            indent.push_str("    ");
        }
        let ins = format!("\n{indent}");
        doc.text.replace_range(ba..bb, &ins);
        let nc = a + ins.chars().count();
        state
            .cursor
            .set_char_range(Some(CCursorRange::one(CCursor::new(nc))));
        state.store(u.ctx(), editor_id);
    }
    let before = doc.text.clone();
    let mut layouter = |ui: &Ui, buf: &dyn TextBuffer, _wrap: f32| -> Arc<egui::Galley> {
        let job = highlight(buf.as_str(), font.clone(), &marks, current);
        ui.fonts_mut(|f| f.layout_job(job))
    };
    let mut new_cursor: Option<usize> = None;
    let mut scroll_to: Option<egui::Rect> = None;
    egui::ScrollArea::both()
        .id_salt(("script_scroll", path))
        .max_height(code_h)
        .auto_shrink([false, false])
        .show(u, |u| {
            u.horizontal_top(|u| {
                // Gutter: breakpoint column, then line numbers.
                let lines = doc.text.split('\n').count().max(1);
                let digits = lines.to_string().len().max(3);
                let gutter_w = digits as f32 * 8.0 + 30.0;
                let (gutter, gutter_resp) = u.allocate_exact_size(
                    egui::vec2(gutter_w, lines as f32 * row_h + 4.0),
                    egui::Sense::click(),
                );
                let gutter_resp = gutter_resp.on_hover_cursor(egui::CursorIcon::PointingHand);
                // Execution-line backgrounds go under the text.
                let line_bg = u.painter().add(egui::Shape::Noop);
                let te = egui::TextEdit::multiline(&mut doc.text)
                    .id(editor_id)
                    .code_editor()
                    .lock_focus(true)
                    .desired_width(f32::INFINITY)
                    .desired_rows(((code_h / row_h) as usize).max(4))
                    .frame(egui::Frame::NONE)
                    .layouter(&mut layouter);
                let out = te.show(u);
                let cursor_line = out.cursor_range.map(|r| {
                    let b = byte_index(&doc.text, r.primary.index.0);
                    doc.text[..b].matches('\n').count() + 1
                });
                // Paint the gutter aligned to the galley rows (rows are
                // pixel-rounded, so `line * row_h` drifts in long files).
                let painter = u.painter_at(gutter.expand2(egui::vec2(0.0, 2.0)));
                let top = out.galley_pos.y;
                // One mapping both ways: line -> y for painting, y -> line
                // for clicks and hovers (relative to the galley).
                let tops = line_tops(&out.galley);
                let bottom = out.galley.rows.last().map_or(row_h, |r| r.rect().max.y);
                let line_y = |line: usize| {
                    top + tops
                        .get(line.saturating_sub(1))
                        .copied()
                        .unwrap_or(line.saturating_sub(1) as f32 * row_h)
                };
                let line_at = |y: f32| gutter_line(y - top, &tops, bottom);
                let mark_x = gutter.min.x + 8.0;
                let hovered_line = u
                    .ctx()
                    .pointer_hover_pos()
                    .filter(|p| gutter.contains(*p))
                    .and_then(|p| line_at(p.y));
                if gutter_resp.clicked()
                    && let Some(p) = gutter_resp.interact_pointer_pos()
                {
                    toggle_line = line_at(p.y);
                }
                let mut bgs = Vec::new();
                for (line, color) in [
                    (exec.selected, super::debugger::FRAME_LINE),
                    (exec.current, super::debugger::EXEC_LINE),
                ] {
                    if let Some(line) = line {
                        let y = line_y(line as usize);
                        bgs.push(egui::Shape::rect_filled(
                            egui::Rect::from_min_max(
                                egui::pos2(out.galley_pos.x - 2.0, y),
                                egui::pos2(u.clip_rect().max.x, y + row_h),
                            ),
                            0.0,
                            color,
                        ));
                    }
                }
                u.painter().set(line_bg, egui::Shape::Vec(bgs));
                for line in 1..=lines {
                    let y = line_y(line);
                    if y > u.clip_rect().max.y || y + row_h < u.clip_rect().min.y {
                        continue;
                    }
                    let err = error_lines.get(&line);
                    let color = if let Some(d) = err {
                        diag::color(d)
                    } else if cursor_line == Some(line) {
                        PALETTE.text
                    } else {
                        PALETTE.text_faint
                    };
                    painter.text(
                        egui::pos2(gutter.max.x - 10.0, y + row_h / 2.0),
                        egui::Align2::RIGHT_CENTER,
                        line.to_string(),
                        FontId::monospace(12.0),
                        color,
                    );
                    let mid = egui::pos2(mark_x, y + row_h / 2.0);
                    let line_no = u32::try_from(line).unwrap_or(u32::MAX);
                    let has_bp = breakpoints.contains(&line_no);
                    if has_bp && unverified(code_lines.as_ref(), line_no) {
                        // On a line without code (the script changed, or it
                        // does not compile): it cannot stop there.
                        painter.circle_stroke(
                            mid,
                            4.5,
                            egui::Stroke::new(1.5, super::debugger::BREAKPOINT),
                        );
                    } else if has_bp {
                        painter.circle_filled(mid, 5.0, super::debugger::BREAKPOINT);
                    } else if hovered_line == Some(line) {
                        painter.circle_filled(
                            mid,
                            5.0,
                            super::debugger::BREAKPOINT.gamma_multiply(0.35),
                        );
                    }
                    if u32::try_from(line).ok() == exec.current {
                        // The execution arrow, drawn over a breakpoint.
                        let (h, w) = (5.0, 7.0);
                        painter.add(egui::Shape::convex_polygon(
                            vec![
                                egui::pos2(mid.x - w / 2.0, mid.y - h),
                                egui::pos2(mid.x + w / 2.0 + 1.0, mid.y),
                                egui::pos2(mid.x - w / 2.0, mid.y + h),
                            ],
                            super::debugger::EXEC_ARROW,
                            egui::Stroke::new(1.0, PALETTE.bg_deep),
                        ));
                    }
                    if let Some(d) = err
                        && !has_bp
                    {
                        painter.circle_filled(mid, 3.0, diag::color(d));
                    }
                }
                // Squiggles under exactly the text each diagnostic is about;
                // hovering the squiggled text shows its message and help.
                let origin = out.galley_pos.to_vec2();
                let mut marks = Vec::new();
                for d in &diagnostics {
                    let Some((a, b)) = diag::char_range(&doc.text, d) else {
                        continue;
                    };
                    let ra = out.galley.pos_from_cursor(CCursor::new(a));
                    let rb = out.galley.pos_from_cursor(CCursor::new(b));
                    // A range wrapped onto the next row ends at its row's end.
                    let x1 = if (rb.min.y - ra.min.y).abs() < 1.0 {
                        rb.min.x
                    } else {
                        out.galley
                            .rows
                            .iter()
                            .find(|r| (r.rect().min.y - ra.min.y).abs() < 1.0)
                            .map_or(ra.max.x, |r| r.rect().max.x)
                    };
                    let mark = egui::Rect::from_min_max(
                        ra.min + origin,
                        egui::pos2(
                            (x1 + origin.x).max(ra.min.x + origin.x + 6.0),
                            ra.max.y + origin.y,
                        ),
                    );
                    squiggle(
                        u.painter(),
                        mark.min.x,
                        mark.max.x,
                        mark.max.y - 1.0,
                        diag::color(d),
                    );
                    marks.push((mark, d));
                }
                // (Not over an open completion list.)
                if doc.completion.is_none()
                    && let Some(p) = out.response.hover_pos()
                    && let Some(d) = diag::hovered(&marks, p)
                {
                    diagnostic_tooltip(u, "code_diag_tip", d);
                }
                // Hover a gutter error dot / line number for its message.
                if let Some(p) = u.ctx().pointer_hover_pos()
                    && gutter.contains(p)
                {
                    let line = line_at(p.y).unwrap_or(0);
                    if let Some(d) = error_lines.get(&line) {
                        diagnostic_tooltip(u, "gutter_tip", d);
                    }
                }
                // Editor conveniences.
                if doc.text != before
                    && let Some(r) = out.cursor_range
                {
                    let c = post_edit(&before, &mut doc.text, r.primary.index.0);
                    if c != r.primary.index.0
                        || doc.text.chars().count() != before.chars().count() + 1
                    {
                        new_cursor = Some(c);
                    }
                }
                // Completion: refresh the list after typing (or Ctrl+Space)
                // and show it under the cursor.
                if let Some(r) = out.cursor_range
                    && out.response.has_focus()
                {
                    let typed = doc.text != before;
                    if typed || force_complete {
                        let cur = byte_index(&doc.text, r.primary.index.0);
                        let last = doc.text[..cur].chars().last();
                        let word_char =
                            last.is_some_and(|c| c.is_ascii_alphanumeric() || c == '_' || c == '.');
                        let items = if word_char || force_complete {
                            let text = &doc.text;
                            let cache = &mut doc.member_probe;
                            super::completion::complete_typed(text, cur, force_complete, |at| {
                                // Parsing and checking runs once per dot,
                                // not on every letter of the member name.
                                cache.get(text, at, cur, || {
                                    let overrides: HashMap<String, String> = others
                                        .iter()
                                        .map(|&(p, t)| (p.to_string(), t.to_string()))
                                        .collect();
                                    core.script_members_at(path, text, at, &overrides)
                                        .ok()
                                        .flatten()
                                })
                            })
                        } else {
                            Vec::new()
                        };
                        doc.completion = (!items.is_empty()).then_some((items, 0));
                        doc.completion_nav = false;
                    }
                    if let Some((items, index)) = &doc.completion {
                        let cursor_rect = out.galley.pos_from_cursor(r.primary);
                        let pos = out.galley_pos
                            + cursor_rect.left_bottom().to_vec2()
                            + egui::vec2(0.0, 2.0);
                        let mut clicked: Option<usize> = None;
                        egui::Area::new(egui::Id::unique(("completion", path)))
                            .order(egui::Order::Foreground)
                            .fixed_pos(pos)
                            .show(u.ctx(), |a| {
                                egui::Frame::popup(a.style()).inner_margin(4).show(a, |a| {
                                    a.set_min_width(260.0);
                                    for (i, it) in items.iter().take(12).enumerate() {
                                        let sel = i == *index;
                                        let resp = a
                                            .horizontal(|a| {
                                                let r = a.selectable_label(
                                                    sel,
                                                    RichText::new(&it.label).monospace(),
                                                );
                                                a.label(
                                                    RichText::new(&it.detail)
                                                        .small()
                                                        .color(PALETTE.text_faint)
                                                        .monospace(),
                                                );
                                                r
                                            })
                                            .inner;
                                        if resp.clicked() {
                                            clicked = Some(i);
                                        }
                                    }
                                    if let Some(it) = items.get(*index)
                                        && !it.doc.is_empty()
                                    {
                                        a.separator();
                                        a.set_max_width(360.0);
                                        a.label(
                                            RichText::new(&it.doc).small().color(PALETTE.text_dim),
                                        );
                                    }
                                });
                            });
                        if let Some(i) = clicked {
                            let item = items[i].clone();
                            let cur = byte_index(&doc.text, r.primary.index.0);
                            let (start, _, _) = super::completion::word_at(&doc.text, cur);
                            doc.text.replace_range(start..cur, &item.insert);
                            new_cursor =
                                Some(char_index(&doc.text, start) + item.insert.chars().count());
                            doc.completion = None;
                        }
                    }
                } else if !out.response.has_focus() {
                    doc.completion = None;
                }
                if let Some((line, col)) = goto {
                    let b = offset_of(&doc.text, line, col);
                    let ci = char_index(&doc.text, b);
                    new_cursor = Some(ci);
                    let y = line_y(line);
                    scroll_to = Some(egui::Rect::from_min_size(
                        egui::pos2(out.galley_pos.x, y),
                        egui::vec2(10.0, row_h),
                    ));
                }
                if let Some(c) = new_cursor {
                    let mut state = out.state.clone();
                    state
                        .cursor
                        .set_char_range(Some(CCursorRange::one(CCursor::new(c))));
                    state.store(u.ctx(), editor_id);
                    if goto.is_some() {
                        u.memory_mut(|m| m.request_focus(editor_id));
                    }
                }
                // A find match to select (focus stays in the find bar).
                if let Some((a, b)) = select {
                    let (line, _) = crate::core::line_col(&doc.text, a);
                    let mut state = out.state.clone();
                    state.cursor.set_char_range(Some(CCursorRange::two(
                        CCursor::new(char_index(&doc.text, a)),
                        CCursor::new(char_index(&doc.text, b)),
                    )));
                    state.store(u.ctx(), editor_id);
                    let y = line_y(line);
                    scroll_to = Some(egui::Rect::from_min_size(
                        egui::pos2(out.galley_pos.x, y),
                        egui::vec2(10.0, row_h),
                    ));
                }
            });
            if let Some(r) = scroll_to {
                u.scroll_to_rect(r, Some(egui::Align::Center));
            }
        });

    // Diagnostics strip.
    let mut jump = None;
    let mut fix = None;
    egui::Frame::new()
        .fill(PALETTE.bg_deep)
        .corner_radius(4)
        .inner_margin(egui::Margin::symmetric(6, 4))
        .show(u, |u| {
            u.set_min_height(strip_h - 8.0);
            egui::ScrollArea::vertical()
                .id_salt(("diag", path))
                .max_height(strip_h - 8.0)
                .auto_shrink([false, true])
                .show(u, |u| {
                    if doc.diagnostics.is_empty() {
                        u.label(
                            RichText::new(format!("{}  No problems in this script.", icons::CHECK))
                                .color(PALETTE.text_faint),
                        );
                    }
                    for d in &doc.diagnostics {
                        let icon = if d.is_error() {
                            icons::WARNING_CIRCLE
                        } else {
                            icons::WARNING
                        };
                        let text = RichText::new(format!("{icon}  {}", diag::strip_line(d)))
                            .color(diag::color(d))
                            .monospace();
                        u.horizontal(|u| {
                            if let Some(s) = &d.suggestion
                                && diag::apply_fix(&doc.text, d).is_some()
                                && u.small_button(format!("Change to {s}"))
                                    .on_hover_text(format!(
                                        "Replace the underlined name with `{s}`"
                                    ))
                                    .clicked()
                            {
                                fix = Some(d.clone());
                            }
                            if u.add(egui::Label::new(text).sense(egui::Sense::click()))
                                .on_hover_cursor(egui::CursorIcon::PointingHand)
                                .on_hover_text("Go to this line")
                                .clicked()
                            {
                                jump = Some((d.line as usize, d.col as usize));
                            }
                        });
                    }
                });
        });
    if let Some(j) = jump {
        doc.goto = Some(j);
    }
    if let Some(d) = fix
        && let Some((text, cursor)) = diag::apply_fix(&doc.text, &d)
    {
        doc.text = text;
        // Back to the code, typing on right after the fixed name.
        doc.goto = Some(cursor);
        status_after = Some(format!(
            "Changed to `{}`",
            d.suggestion.as_deref().unwrap_or_default()
        ));
    }
    if let Some(msg) = status_after {
        ui.status(msg);
    }
    if let Some(line) = toggle_line {
        super::debugger::toggle(core, ui, path, line);
    }
    if do_save {
        save(core, ui, path);
    }
}

/// Draws a wavy underline from `x0` to `x1` at baseline `y`.
fn squiggle(painter: &egui::Painter, x0: f32, x1: f32, y: f32, color: Color32) {
    let mut pts = Vec::new();
    let mut x = x0;
    let mut up = true;
    while x < x1 {
        pts.push(egui::pos2(x, if up { y - 1.5 } else { y + 0.5 }));
        x += 3.0;
        up = !up;
    }
    pts.push(egui::pos2(x1, if up { y - 1.5 } else { y + 0.5 }));
    painter.add(egui::Shape::line(pts, egui::Stroke::new(1.0, color)));
}

/// A tooltip at the pointer with a diagnostic's message and help.
fn diagnostic_tooltip(u: &Ui, id: &str, d: &ember_runtime::ScriptDiagnostic) {
    egui::Tooltip::always_open(
        u.ctx().clone(),
        u.layer_id(),
        egui::Id::unique(id),
        egui::PopupAnchor::Pointer,
    )
    .show(|u| {
        let mut lines = diag::tooltip(d)
            .lines()
            .map(str::to_owned)
            .collect::<Vec<_>>();
        let first = lines.remove(0);
        u.label(RichText::new(first).color(diag::color(d)));
        for help in lines {
            u.label(RichText::new(help).color(PALETTE.text));
        }
    });
}

/// The top of every logical line, relative to the galley (wrapped rows
/// belong to the line they continue).
pub fn line_tops(galley: &egui::Galley) -> Vec<f32> {
    let mut out = Vec::new();
    let mut new_line = true;
    for row in &galley.rows {
        if new_line {
            out.push(row.pos.y);
        }
        new_line = row.ends_with_newline;
    }
    out
}

/// The egui id of a script's text editor.
pub fn editor_id(path: &str) -> egui::Id {
    egui::Id::unique(("script_editor", path))
}

/// Widget ids of the find and replace fields of the script whose editor
/// is `editor`.
fn find_field_ids(editor: egui::Id) -> [egui::Id; 2] {
    [editor.with("find_field"), editor.with("replace_field")]
}

/// Is `focused` (a widget id) part of the script editor of `path`: the code
/// editor or its find and replace fields?
pub fn owns_focus(path: &str, focused: egui::Id) -> bool {
    let editor = editor_id(path);
    focused == editor || find_field_ids(editor).contains(&focused)
}

/// What the find bar produced this frame.
#[derive(Debug, Default)]
struct FindBarOutcome {
    /// Matches to highlight.
    marks: Arc<[(usize, usize)]>,
    /// The current match.
    current: Option<(usize, usize)>,
    /// Status bar message (e.g. after Replace All).
    message: Option<String>,
}

/// Draws the find & replace bar of `doc` and applies what the user did
/// (moving between matches, replacing). `editor` is the code editor's
/// widget id, `cursor` its cursor (byte offset).
fn find_bar(u: &mut Ui, doc: &mut ScriptDoc, editor: egui::Id, cursor: usize) -> FindBarOutcome {
    let focus = std::mem::take(&mut doc.focus_find);
    let Some(st) = doc.find.as_mut() else {
        return FindBarOutcome::default();
    };
    let [field_id, replace_id] = find_field_ids(editor);
    // Tab / Shift+Tab switch between the find and replace fields (instead
    // of walking through the toggle buttons).
    let tab_to = u.memory(|m| m.focused()).and_then(|f| match () {
        _ if !st.show_replace => None,
        _ if f == field_id => Some(replace_id),
        _ if f == replace_id => Some(field_id),
        _ => None,
    });
    if let Some(target) = tab_to
        && u.input_mut(|i| i.consume_key(egui::Modifiers::NONE, egui::Key::Tab))
    {
        u.memory_mut(|m| {
            m.request_focus(target);
            // egui already queued its own Tab focus move this frame.
            m.move_focus(egui::FocusDirection::None);
        });
    }
    let mut nav: Option<bool> = None;
    let mut replace_one = false;
    let mut replace_every = false;
    let mut close = false;
    let before = st.clone();
    let marks = doc.find_matches.get(st, &doc.text);
    if st.current.is_some_and(|c| marks.binary_search(&c).is_err()) {
        st.current = None;
    }
    let (enter, shift, esc, f3) = u.input(|i| {
        (
            i.key_pressed(egui::Key::Enter),
            i.modifiers.shift,
            i.key_pressed(egui::Key::Escape),
            i.key_pressed(egui::Key::F3),
        )
    });
    egui::Frame::new()
        .fill(PALETTE.bg_deep)
        .corner_radius(4)
        .inner_margin(egui::Margin::symmetric(6, 3))
        .show(u, |u| {
            u.horizontal(|u| {
                let r = u.add(
                    egui::TextEdit::singleline(&mut st.query)
                        .id(field_id)
                        .hint_text("Find")
                        .desired_width(220.0),
                );
                if focus {
                    r.request_focus();
                }
                if r.lost_focus() && enter {
                    nav = Some(!shift);
                    r.request_focus();
                }
                if (r.has_focus() || r.lost_focus()) && esc {
                    close = true;
                }
                let toggle = |u: &mut Ui, on: &mut bool, text: RichText, tip: &str| {
                    if u.add(
                        egui::Button::new(text)
                            .selected(*on)
                            .frame_when_inactive(false),
                    )
                    .on_hover_text(tip)
                    .clicked()
                    {
                        *on = !*on;
                    }
                };
                toggle(
                    u,
                    &mut st.case_sensitive,
                    RichText::new(icons::TEXT_AA),
                    "Match case",
                );
                toggle(
                    u,
                    &mut st.whole_word,
                    RichText::new("ab").underline().monospace(),
                    "Match whole word",
                );
                if widgets::icon_button(u, icons::ARROW_UP, "Previous match (Shift+Enter)")
                    .clicked()
                {
                    nav = Some(false);
                }
                if widgets::icon_button(u, icons::ARROW_DOWN, "Next match (Enter, F3)").clicked() {
                    nav = Some(true);
                }
                let label = if st.query.is_empty() {
                    String::new()
                } else {
                    find::match_label(marks.len(), st.current_index(&marks))
                };
                u.label(RichText::new(label).small().color(
                    if marks.is_empty() && !st.query.is_empty() {
                        PALETTE.error
                    } else {
                        PALETTE.text_faint
                    },
                ));
                u.with_layout(egui::Layout::right_to_left(egui::Align::Center), |u| {
                    if widgets::icon_button(u, icons::X, "Close (Esc)").clicked() {
                        close = true;
                    }
                    let tip = if st.show_replace {
                        "Hide replace".to_owned()
                    } else {
                        super::commands::Command::Replace.tip(u.ctx(), "Replace")
                    };
                    if u.add(
                        egui::Button::new(RichText::new(icons::PENCIL_SIMPLE))
                            .selected(st.show_replace)
                            .frame_when_inactive(false),
                    )
                    .on_hover_text(tip)
                    .clicked()
                    {
                        st.show_replace = !st.show_replace;
                    }
                });
            });
            if st.show_replace {
                u.horizontal(|u| {
                    let r = u.add(
                        egui::TextEdit::singleline(&mut st.replacement)
                            .id(replace_id)
                            .hint_text("Replace")
                            .desired_width(220.0),
                    );
                    if r.lost_focus() && enter {
                        replace_one = true;
                        r.request_focus();
                    }
                    if (r.has_focus() || r.lost_focus()) && esc {
                        close = true;
                    }
                    if u.add_enabled(!marks.is_empty(), egui::Button::new("Replace"))
                        .on_hover_text("Replace this match and go to the next (Enter)")
                        .clicked()
                    {
                        replace_one = true;
                    }
                    if u.add_enabled(!marks.is_empty(), egui::Button::new("Replace All"))
                        .on_hover_text("Replace every match in this script")
                        .clicked()
                    {
                        replace_every = true;
                    }
                });
            }
        });
    if close {
        doc.find = None;
        return FindBarOutcome::default();
    }
    if f3 {
        nav = Some(!shift);
    }
    let mut message = None;
    // Typing in the find field (or toggling an option) jumps to the first
    // match at or after the current one, like an incremental search.
    let query_changed = st.query != before.query
        || st.case_sensitive != before.case_sensitive
        || st.whole_word != before.whole_word;
    if query_changed {
        let anchor = before.current.map_or(cursor, |(a, _)| a);
        st.current = None;
        let marks = doc.find_matches.get(st, &doc.text);
        if let Some(m) = find::step(&marks, anchor, None, true) {
            st.current = Some(m);
            doc.select = Some(m);
        }
    }
    if replace_every {
        let (text, n) = find::replace_every(&doc.text, st);
        if n > 0 {
            record_undo_point(u.ctx(), editor, &doc.text);
            doc.text = text;
            st.current = None;
            message = Some(format!(
                "Replaced {n} occurrence{}",
                if n == 1 { "" } else { "s" }
            ));
        }
    } else if replace_one {
        match st
            .current
            .and_then(|c| find::replace_current(&doc.text, st, c))
        {
            Some((text, next)) => {
                record_undo_point(u.ctx(), editor, &doc.text);
                doc.text = text;
                st.current = next;
                doc.select = next;
            }
            None => nav = Some(true),
        }
    }
    if let Some(forward) = nav {
        let marks = doc.find_matches.get(st, &doc.text);
        if let Some(m) = find::step(&marks, cursor, st.current, forward) {
            st.current = Some(m);
            doc.select = Some(m);
        }
    }
    FindBarOutcome {
        marks: doc.find_matches.get(st, &doc.text),
        current: st.current,
        message,
    }
}

/// Makes a programmatic edit (Replace / Replace All, made from the find
/// bar while the code editor is not focused, so egui's undoer never sees
/// it) one step of the editor's own Ctrl+Z history. Call it with the text
/// *before* the edit: that state becomes an undo point (committing any
/// typing still in flux). No point is pushed for the text after the edit:
/// egui adds it itself once the editor shows the new text, and a point
/// pushed here would carry a cursor the user then moves, making the first
/// Ctrl+Z restore only the cursor.
fn record_undo_point(ctx: &egui::Context, editor: egui::Id, before: &str) {
    let mut state = egui::TextEdit::load_state(ctx, editor).unwrap_or_default();
    let n = before.chars().count();
    let cursor = state.cursor.char_range().map_or_else(
        || CCursorRange::one(CCursor::new(n)),
        |r| {
            CCursorRange::two(
                CCursor::new(r.secondary.index.0.min(n)),
                CCursor::new(r.primary.index.0.min(n)),
            )
        },
    );
    let mut undoer = state.undoer();
    undoer.add_undo(&(cursor, before.to_owned()));
    state.set_undoer(undoer);
    state.store(ctx, editor);
}

/// Tab title for a script ("player.spk ●" when dirty).
pub fn title(ui: &UiState, path: &str) -> String {
    let name = path.rsplit('/').next().unwrap_or(path);
    let dirty = ui.scripts.get(path).is_some_and(ScriptDoc::dirty);
    format!(
        "{}  {name}{}",
        icons::FILE_CODE,
        if dirty { " ●" } else { "" }
    )
}

/// Seconds between disk checks.
pub const DISK_POLL: Duration = Duration::from_millis(800);

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn line_tops_follow_the_galley_rows() {
        let ctx = egui::Context::default();
        let mut tops = Vec::new();
        let mut rows = Vec::new();
        let text: String = (0..300).map(|i| format!("line {i}\n")).collect();
        let mut out = ctx.run_ui(egui::RawInput::default(), |ui| {
            let g = ui.fonts_mut(|f| {
                f.layout_no_wrap(text.clone(), FontId::monospace(13.0), Color32::WHITE)
            });
            tops = line_tops(&g);
            rows = g.rows.iter().map(|r| r.pos.y).collect::<Vec<f32>>();
        });
        out.textures_delta.clear();
        // 300 lines plus the empty one after the last newline.
        assert_eq!(tops.len(), 301);
        assert_eq!(tops, rows);
        assert!(tops.windows(2).all(|w| w[1] > w[0]));
    }

    fn has_tab(ui: &UiState, path: &str) -> bool {
        let tab = Tab::Script(path.to_string());
        ui.dock.iter_all_tabs().any(|(_, t)| *t == tab)
    }

    #[test]
    fn dont_save_closes_a_modified_script_tab() {
        let dir = tempfile::tempdir().unwrap();
        let mut core = EditorCore::open(dir.path(), true).unwrap();
        let path = "scripts/close_me.spk";
        core.write_script(path, "fn on_start() {\n}\n", false)
            .unwrap();
        let mut ui = UiState::default();
        open(&mut core, &mut ui, path);
        ui.apply_tab_requests();
        assert!(has_tab(&ui, path));
        ui.scripts
            .get_mut(path)
            .unwrap()
            .text
            .push_str("// unsaved\n");

        close(&mut core, &mut ui, path, false);
        assert!(!has_tab(&ui, path), "the tab closes in the same frame");
        assert!(!ui.scripts.contains_key(path));
        // Later frames do not bring it back.
        ui.apply_tab_requests();
        assert!(!has_tab(&ui, path));
        assert_eq!(
            core.assets.read_string(path).unwrap(),
            "fn on_start() {\n}\n",
            "nothing was saved"
        );
    }

    #[test]
    fn saving_over_an_outside_change_asks_instead_of_overwriting() {
        let dir = tempfile::tempdir().unwrap();
        let mut core = EditorCore::open(dir.path(), true).unwrap();
        let path = "scripts/shared.spk";
        core.write_script(path, "fn on_start() {\n}\n", false)
            .unwrap();
        let mut ui = UiState::default();
        open(&mut core, &mut ui, path);
        let mine = "fn on_start() {\n    print(\"mine\")\n}\n";
        ui.scripts.get_mut(path).unwrap().text = mine.to_string();
        // Changed elsewhere within one disk poll: the tab does not know yet.
        let theirs = "fn on_start() {\n    print(\"theirs\")\n}\n";
        std::fs::write(dir.path().join(path), theirs).unwrap();
        save(&mut core, &mut ui, path);
        assert_eq!(core.assets.read_string(path).unwrap(), theirs, "kept");
        let doc = &ui.scripts[path];
        assert!(doc.conflict, "the tab shows Reload / Keep my version");
        assert!(doc.dirty(), "the buffer keeps the user's work");
        // Saving again without choosing still does not overwrite.
        save(&mut core, &mut ui, path);
        assert_eq!(core.assets.read_string(path).unwrap(), theirs);
        // "Keep my version", then save: replaces the file, deliberately.
        keep_my_version(&core, &mut ui, path);
        assert!(!ui.scripts[path].conflict);
        assert!(ui.scripts[path].dirty());
        save(&mut core, &mut ui, path);
        assert_eq!(core.assets.read_string(path).unwrap(), mine);
        assert!(!ui.scripts[path].dirty());
    }

    #[test]
    fn save_and_close_writes_then_closes() {
        let dir = tempfile::tempdir().unwrap();
        let mut core = EditorCore::open(dir.path(), true).unwrap();
        let path = "scripts/close_me.spk";
        core.write_script(path, "fn on_start() {\n}\n", false)
            .unwrap();
        let mut ui = UiState::default();
        open(&mut core, &mut ui, path);
        ui.apply_tab_requests();
        let edited = "fn on_start() {\n    print(\"x\")\n}\n";
        ui.scripts.get_mut(path).unwrap().text = edited.into();
        close(&mut core, &mut ui, path, true);
        assert!(!has_tab(&ui, path));
        assert_eq!(core.assets.read_string(path).unwrap(), edited);
    }

    #[test]
    fn loading_a_restored_tab_does_not_reopen_it() {
        let dir = tempfile::tempdir().unwrap();
        let mut core = EditorCore::open(dir.path(), true).unwrap();
        let path = "scripts/a.spk";
        core.write_script(path, "fn on_start() {\n}\n", false)
            .unwrap();
        let mut ui = UiState::default();
        assert!(load(&core, &mut ui, path));
        assert!(ui.scripts.contains_key(path));
        assert!(ui.tab_requests.is_empty());
        assert!(!load(&core, &mut ui, "scripts/missing.spk"));
    }

    #[test]
    fn enter_accepts_only_when_it_completes_something() {
        // A typed partial that is a strict prefix: accept (VS Code habit).
        assert!(enter_accepts("pri", "print", false));
        assert!(enter_accepts("Vec", "vec3", false), "case-insensitive");
        assert!(enter_accepts("set_p", "set_position(x, y, z)", false));
        // The word is complete: newline.
        assert!(!enter_accepts("print", "print", false));
        assert!(!enter_accepts("speed", "speed", false));
        // The list appeared without typing (after `.` or Ctrl+Space).
        assert!(!enter_accepts("", "position", false));
        // A loose match is not completed by Enter.
        assert!(!enter_accepts("pos", "set_position", false));
        // Picking with the arrows always accepts.
        assert!(enter_accepts("", "position", true));
        assert!(enter_accepts("print", "print", true));
        // A fresh list starts un-navigated.
        assert!(!ScriptDoc::default().completion_nav);
    }

    #[test]
    fn letters_typed_before_enter_in_one_frame_are_taken_first() {
        use egui::{Event, Key, Modifiers};
        let key = |k| Event::Key {
            key: k,
            physical_key: None,
            pressed: true,
            repeat: false,
            modifiers: Modifiers::NONE,
        };
        let mut events = vec![
            key(Key::N),
            Event::Text("n".into()),
            key(Key::Enter),
            Event::Text("x".into()),
        ];
        assert!(text_before_key(&events, Key::Enter));
        assert_eq!(take_text_before_confirm(&mut events), Some("n".into()));
        // The letter is gone; Enter and what follows it stay in order.
        assert_eq!(events.len(), 3);
        assert!(matches!(
            events[1],
            Event::Key {
                key: Key::Enter,
                ..
            }
        ));
        assert!(!text_before_key(&events, Key::Enter));
        // Other edits before Enter keep their order: nothing is taken.
        let mut events = vec![
            Event::Text("n".into()),
            key(Key::Backspace),
            key(Key::Enter),
        ];
        assert_eq!(take_text_before_confirm(&mut events), None);
        assert_eq!(events.len(), 3);
        // No Enter or Tab: nothing to do.
        let mut events = vec![Event::Text("n".into())];
        assert_eq!(take_text_before_confirm(&mut events), None);
        let mut events = vec![Event::Text("a".into()), key(Key::Tab)];
        assert_eq!(take_text_before_confirm(&mut events), Some("a".into()));
    }

    fn colors(job: &LayoutJob, source: &str, needle: &str) -> Color32 {
        let at = source.find(needle).unwrap();
        job.sections
            .iter()
            .find(|s| s.byte_range.start.0 <= at && at < s.byte_range.end.0)
            .map(|s| s.format.color)
            .unwrap()
    }

    #[test]
    fn highlights_keywords_types_hooks_strings_and_comments() {
        let src = "// hello\nexport var speed: float = 2.0\nfn on_update(dt: float) {\n    print(\"hi\")\n    self.x = 1\n}\n";
        let job = highlight(src, FontId::monospace(13.0), &[], None);
        let total: String = job
            .sections
            .iter()
            .map(|s| &src[s.byte_range.start.0..s.byte_range.end.0])
            .collect();
        assert_eq!(total, src, "every byte is covered exactly once");
        assert_eq!(colors(&job, src, "// hello"), syntax::COMMENT);
        assert_eq!(colors(&job, src, "export"), syntax::KEYWORD);
        assert_eq!(colors(&job, src, "float"), syntax::TYPE);
        assert_eq!(colors(&job, src, "on_update"), syntax::HOOK);
        assert_eq!(colors(&job, src, "print"), syntax::FUNCTION);
        assert_eq!(colors(&job, src, "\"hi\""), syntax::STRING);
        assert_eq!(colors(&job, src, "2.0"), syntax::NUMBER);
        assert_eq!(colors(&job, src, "self"), syntax::SELF_KW);
    }

    #[test]
    fn highlights_new_language_keywords() {
        let src = "import \"scripts/lib/u.spk\"\nstruct P { x: int }\nenum S { A, B }\nconst N = 1\nfn f(s: S) {\n    match s {\n        S.A => {}\n        S.B => {}\n    }\n}\n";
        let job = highlight(src, FontId::monospace(13.0), &[], None);
        for kw in ["import", "struct", "enum", "const", "match"] {
            assert_eq!(colors(&job, src, kw), syntax::KEYWORD, "{kw}");
        }
    }

    #[test]
    fn highlight_survives_garbage_and_unicode() {
        for src in [
            "",
            "@@@ ### \u{1F600}",
            "fn (((",
            "\"unterminated",
            "/* open comment",
            "é = 1 // ü",
        ] {
            let job = highlight(src, FontId::monospace(13.0), &[(0, 1)], None);
            let total: String = job
                .sections
                .iter()
                .map(|s| &src[s.byte_range.start.0..s.byte_range.end.0])
                .collect();
            assert_eq!(total, src);
        }
    }

    #[test]
    fn find_marks_split_sections() {
        let src = "let speed = 1\nspeed = 2\n";
        let job = highlight(
            src,
            FontId::monospace(13.0),
            &[(4, 9), (14, 19)],
            Some((14, 19)),
        );
        let marked: Vec<(&str, Color32)> = job
            .sections
            .iter()
            .filter(|s| s.format.background != Color32::TRANSPARENT)
            .map(|s| {
                (
                    &src[s.byte_range.start.0..s.byte_range.end.0],
                    s.format.background,
                )
            })
            .collect();
        assert_eq!(
            marked,
            vec![("speed", MATCH_BG), ("speed", CURRENT_MATCH_BG)],
            "the current match stands out"
        );
    }

    #[test]
    fn many_marks_and_marks_spanning_tokens_are_all_drawn() {
        // 20k matches: every one is marked exactly once, the text is kept,
        // and a match spanning several tokens is split across them.
        let src = "x = y\n".repeat(10_000);
        let marks: Vec<(usize, usize)> = (0..10_000)
            .flat_map(|i| [(i * 6, i * 6 + 1), (i * 6 + 2, i * 6 + 5)])
            .collect();
        let job = highlight(&src, FontId::monospace(13.0), &marks, None);
        assert_eq!(job.text, src);
        let marked: String = job
            .sections
            .iter()
            .filter(|s| s.format.background == MATCH_BG)
            .map(|s| &src[s.byte_range.start.0..s.byte_range.end.0])
            .collect();
        assert_eq!(marked, "x= y".repeat(10_000));
    }

    #[test]
    fn auto_indent_and_dedent() {
        let before = "fn f() {";
        let mut t = "fn f() {\n".to_string();
        let c = post_edit(before, &mut t, 9);
        assert_eq!(t, "fn f() {\n    ");
        assert_eq!(c, 13);
        let before = t.clone();
        let mut t = format!("{before}}}");
        let c = post_edit(&before, &mut t, 14);
        assert_eq!(t, "fn f() {\n}");
        assert_eq!(c, 10);
        // Keeps indentation of the previous line.
        let before = "    x = 1";
        let mut t = "    x = 1\n".to_string();
        post_edit(before, &mut t, 10);
        assert_eq!(t, "    x = 1\n    ");
    }

    #[test]
    fn toggle_comment_round_trips() {
        let t = "fn f() {\n    x = 1\n\n    y = 2\n}\n";
        let (c, a, b) = toggle_comment(t, t.find("x =").unwrap(), t.find("y =").unwrap());
        assert!(
            c.contains("    // x = 1") && c.contains("    // y = 2"),
            "{c}"
        );
        assert!(!c.contains("// }"), "{c}");
        let (u, _, _) = toggle_comment(&c, a, b);
        assert_eq!(u, t);
        let (one, a, b) = toggle_comment("abc", 1, 1);
        assert_eq!(one, "// abc");
        assert_eq!((a, b), (4, 4));
    }

    #[test]
    fn tabs_become_spaces() {
        let before = "a";
        let mut t = "a\t".to_string();
        let c = post_edit(before, &mut t, 2);
        assert_eq!(t, "a    ");
        assert_eq!(c, 5);
    }

    #[test]
    fn gutter_rows_map_to_lines() {
        let tops = [10.0, 26.5, 43.0];
        assert_eq!(gutter_line(5.0, &tops, 59.5), None);
        assert_eq!(gutter_line(10.0, &tops, 59.5), Some(1));
        assert_eq!(gutter_line(26.4, &tops, 59.5), Some(1));
        assert_eq!(gutter_line(26.5, &tops, 59.5), Some(2));
        assert_eq!(gutter_line(59.0, &tops, 59.5), Some(3));
        assert_eq!(gutter_line(59.5, &tops, 59.5), None);
        assert_eq!(gutter_line(20.0, &[], 59.5), None);
        assert_eq!(line_of("a\nb\nc", 0), 1);
        assert_eq!(line_of("a\nb\nc", 2), 2);
        assert_eq!(line_of("a\nb\nc", 99), 3);
    }

    #[test]
    fn offsets_of_lines_and_columns() {
        let t = "ab\ncdé\nf";
        assert_eq!(offset_of(t, 1, 1), 0);
        assert_eq!(offset_of(t, 2, 3), 5);
        assert_eq!(offset_of(t, 2, 99), 7);
        assert_eq!(offset_of(t, 9, 1), t.len());
        assert_eq!(char_index(t, 7), 6);
    }

    #[test]
    fn breakpoints_follow_the_buffer_but_stay_saved_against_the_file() {
        let dir = tempfile::tempdir().unwrap();
        let mut core = EditorCore::open(dir.path(), true).unwrap();
        let src = "fn on_update(dt: float) {\n    let a = 1\n\n    let b = 2\n}\n";
        let path = "scripts/a.spk";
        core.write_script(path, src, false).unwrap();
        let mut ui = UiState::default();
        open(&mut core, &mut ui, path);
        let shown = |ui: &mut UiState, core: &EditorCore| {
            let doc = ui.scripts.get_mut(path).unwrap();
            refresh_doc(core, path, doc);
            doc.breakpoints.iter().copied().collect::<Vec<u32>>()
        };
        let saved = |core: &EditorCore| core.breakpoints_in(path).into_iter().collect::<Vec<u32>>();
        let file = || std::fs::read_to_string(dir.path().join(".ember/debug.json")).unwrap();
        // The blank line 3 snaps to the next line with code.
        super::super::debugger::toggle(&mut core, &mut ui, path, 3);
        assert_eq!(saved(&core), [4]);
        assert_eq!(shown(&mut ui, &core), [4]);
        let on_disk = file();

        // Unsaved edits move what is shown, not what is saved (no writes).
        ui.scripts
            .get_mut(path)
            .unwrap()
            .text
            .insert_str(0, "// one\n// two\n");
        assert_eq!(shown(&mut ui, &core), [6]);
        assert_eq!(saved(&core), [4]);
        assert_eq!(file(), on_disk);

        // A breakpoint toggled in the dirty buffer maps onto the saved text.
        super::super::debugger::toggle(&mut core, &mut ui, path, 4);
        assert_eq!(shown(&mut ui, &core), [4, 6]);
        assert_eq!(saved(&core), [2, 4]);

        // Discarding the edits shows the saved positions again.
        ui.scripts.remove(path);
        open(&mut core, &mut ui, path);
        assert_eq!(shown(&mut ui, &core), [2, 4]);

        // Saving re-anchors the saved breakpoints on the buffer's positions.
        ui.scripts
            .get_mut(path)
            .unwrap()
            .text
            .insert_str(0, "// top\n");
        assert_eq!(shown(&mut ui, &core), [3, 5]);
        save(&mut core, &mut ui, path);
        assert_eq!(saved(&core), [3, 5]);
        assert_eq!(shown(&mut ui, &core), [3, 5]);

        // A change on disk moves them too.
        let doc = ui.scripts.get_mut(path).unwrap();
        doc.disk_mtime = Some(SystemTime::UNIX_EPOCH);
        let changed = format!("// external\n{}", doc.saved);
        std::fs::write(dir.path().join(path), changed).unwrap();
        sync_with_disk(&mut core, &mut ui);
        assert_eq!(saved(&core), [4, 6]);
        assert_eq!(shown(&mut ui, &core), [4, 6]);

        // Removing one elsewhere (Debug panel, RPC) shows up in the buffer.
        core.set_breakpoints(path, &[6]).unwrap();
        assert_eq!(shown(&mut ui, &core), [6]);

        // A breakpoint left on a line without code is shown as unverified.
        let doc = ui.scripts.get_mut(path).unwrap();
        assert!(!unverified(doc.code_lines.as_ref(), 6));
        doc.text = doc.text.replace("    let b = 2", "");
        refresh_doc(&core, path, doc);
        assert!(doc.breakpoints.contains(&6));
        assert!(unverified(doc.code_lines.as_ref(), 6));
        doc.text.push_str("nope(");
        refresh_doc(&core, path, doc);
        assert!(!unverified(doc.code_lines.as_ref(), 6), "unknown");
    }

    #[test]
    fn disk_sync_reloads_clean_and_flags_dirty_docs() {
        let dir = tempfile::tempdir().unwrap();
        let mut core = EditorCore::open(dir.path(), true).unwrap();
        core.write_script("scripts/a.spk", "fn on_start() {\n}\n", false)
            .unwrap();
        core.write_script("scripts/b.spk", "fn on_start() {\n}\n", false)
            .unwrap();
        let mut ui = UiState::default();
        open(&mut core, &mut ui, "scripts/a.spk");
        open(&mut core, &mut ui, "scripts/b.spk");
        ui.scripts
            .get_mut("scripts/b.spk")
            .unwrap()
            .text
            .push_str("// mine\n");
        // Make sure the modification time changes.
        for d in ui.scripts.values_mut() {
            d.disk_mtime = Some(SystemTime::UNIX_EPOCH);
        }
        std::fs::write(dir.path().join("scripts/a.spk"), "// external a\n").unwrap();
        std::fs::write(dir.path().join("scripts/b.spk"), "// external b\n").unwrap();
        sync_with_disk(&mut core, &mut ui);
        assert_eq!(ui.scripts["scripts/a.spk"].text, "// external a\n");
        assert!(!ui.scripts["scripts/a.spk"].conflict);
        assert!(ui.scripts["scripts/b.spk"].conflict);
        assert!(ui.scripts["scripts/b.spk"].text.contains("// mine"));
        assert_eq!(dirty_scripts(&ui), vec!["scripts/b.spk".to_string()]);
    }

    #[test]
    fn find_bar_replacements_are_single_undo_steps() {
        let dir = tempfile::tempdir().unwrap();
        let mut core = EditorCore::open(dir.path(), true).unwrap();
        let path = "scripts/a.spk";
        let original = "var hp = 1\nfn f() {\n    hp = hp + 2\n}\n";
        core.write_script(path, original, false).unwrap();
        let mut ui = UiState::default();
        open(&mut core, &mut ui, path);
        let ctx = egui::Context::default();
        let key = |key, modifiers| egui::Event::Key {
            key,
            physical_key: None,
            pressed: true,
            repeat: false,
            modifiers,
        };
        let mut frame = |events: Vec<egui::Event>, time: f64, ui: &mut UiState| {
            ctx.memory_mut(|m| m.request_focus(editor_id(path)));
            let input = egui::RawInput {
                events,
                time: Some(time),
                ..Default::default()
            };
            let mut out = ctx.run_ui(input, |root| show(root, &mut core, ui, path));
            out.textures_delta.clear();
        };
        frame(vec![], 0.0, &mut ui);
        frame(vec![], 0.1, &mut ui);
        // Replace one, then Replace All, as the find bar does them.
        let st = FindState {
            query: "hp".into(),
            replacement: "health".into(),
            ..Default::default()
        };
        let doc = ui.scripts.get_mut(path).unwrap();
        let (one, _) = find::replace_current(&doc.text, &st, (4, 6)).unwrap();
        record_undo_point(&ctx, editor_id(path), &doc.text);
        doc.text = one.clone();
        frame(vec![], 0.2, &mut ui);
        let doc = ui.scripts.get_mut(path).unwrap();
        let (all, n) = find::replace_every(&doc.text, &st);
        assert_eq!(n, 2);
        record_undo_point(&ctx, editor_id(path), &doc.text);
        doc.text = all.clone();
        frame(vec![], 0.3, &mut ui);
        let text = |ui: &UiState| ui.scripts[path].text.clone();
        assert_eq!(
            text(&ui),
            "var health = 1\nfn f() {\n    health = health + 2\n}\n"
        );
        // Each Ctrl+Z undoes exactly one replacement; redo brings it back.
        frame(
            vec![key(egui::Key::Z, egui::Modifiers::COMMAND)],
            0.4,
            &mut ui,
        );
        assert_eq!(text(&ui), one);
        frame(
            vec![key(egui::Key::Z, egui::Modifiers::COMMAND)],
            0.5,
            &mut ui,
        );
        assert_eq!(text(&ui), original);
        frame(
            vec![key(
                egui::Key::Z,
                egui::Modifiers::COMMAND | egui::Modifiers::SHIFT,
            )],
            0.6,
            &mut ui,
        );
        assert_eq!(text(&ui), one);
    }
}
