//! Code navigation driven through the whole editor GUI
//! ([`super::harness`]): the keys and menus users reach it with, the tabs
//! and panels it opens, and Undo after a rename.

use egui::text::{CCursor, CCursorRange};
use egui::{Key, Modifiers};

use super::harness::Harness;
use super::search_panel::SearchMode;
use super::state::Tab;

const UTIL: &str = "scripts/util.spk";
const MAIN: &str = "scripts/main.spk";
const UTIL_SRC: &str = "// Doubles a number.\nfn twice(x: int) -> int {\n    return x * 2\n}\n";
const MAIN_SRC: &str = "import \"scripts/util.spk\"\n\nfn on_start() {\n    let n = util.twice(2)\n    print(util.twice(n))\n}\n";

fn editor() -> Harness {
    let mut h = Harness::new();
    h.core.write_script(UTIL, UTIL_SRC, false).unwrap();
    h.core.write_script(MAIN, MAIN_SRC, false).unwrap();
    super::script_editor::open(&mut h.core, &mut h.ui, MAIN);
    h.idle();
    h.idle();
    h
}

/// Puts the caret of `path`'s editor at byte `at` and gives it the
/// keyboard (as a click there would).
fn caret_at(h: &mut Harness, path: &str, at: usize) {
    let id = super::script_editor::editor_id(path);
    let text = h.ui.scripts[path].text.clone();
    let c = text[..at].chars().count();
    let mut st = egui::TextEdit::load_state(&h.ctx, id).unwrap_or_default();
    st.cursor
        .set_char_range(Some(CCursorRange::one(CCursor::new(c))));
    st.store(&h.ctx, id);
    h.ctx.memory_mut(|m| m.request_focus(id));
    h.ui.focus.scope = Some(Tab::Script(path.to_string()));
    h.idle();
}

fn active_tab(h: &mut Harness) -> Option<Tab> {
    h.ui.dock.find_active_focused().map(|(_, t)| t.clone())
}

#[test]
fn f12_opens_the_definition_in_its_file() {
    let mut h = editor();
    caret_at(&mut h, MAIN, MAIN_SRC.find("twice").unwrap() + 2);
    h.key(Key::F12, Modifiers::NONE);
    h.idle();
    assert_eq!(active_tab(&mut h), Some(Tab::Script(UTIL.into())));
    let doc = &h.ui.scripts[UTIL];
    let at = UTIL_SRC.find("twice").unwrap();
    // The name is selected (the selection is applied when the tab draws).
    let id = super::script_editor::editor_id(UTIL);
    let range = egui::TextEdit::load_state(&h.ctx, id)
        .and_then(|s| s.cursor.char_range())
        .expect("caret in util.spk");
    let (a, b) = (
        range.primary.index.0.min(range.secondary.index.0),
        range.primary.index.0.max(range.secondary.index.0),
    );
    assert_eq!((a, b), (at, at + 5), "{}", doc.text);
    assert_eq!(h.ui.focus.scope, Some(Tab::Script(UTIL.into())));
}

#[test]
fn shift_f12_lists_references_in_the_usages_tab() {
    let mut h = editor();
    // The Usages tab answers a click even before any search.
    h.ui.focus_tab(Tab::Search);
    h.idle();
    h.idle();
    let tab = h.find_containing("Usages").expect("usages tab");
    h.click(tab.center());
    h.idle();
    assert_eq!(h.ui.search.mode, SearchMode::Usages);
    assert!(h.find_containing("Find All References").is_some());

    super::script_editor::open(&mut h.core, &mut h.ui, MAIN);
    h.idle();
    caret_at(&mut h, MAIN, MAIN_SRC.find("twice").unwrap());
    h.key(Key::F12, Modifiers::SHIFT);
    h.idle();
    let refs = h.ui.search.references.as_ref().expect("references listed");
    assert_eq!(refs.name, "twice");
    assert_eq!(refs.refs.len(), 3, "two calls and the declaration");
    assert_eq!(h.ui.search.mode, SearchMode::Usages);
    h.idle();
    assert!(h.find_containing("References to twice").is_some());
    // A result opens its line.
    let row = h.find_containing("2 def").expect("declaration row");
    h.click(row.center());
    h.idle();
    assert_eq!(active_tab(&mut h), Some(Tab::Script(UTIL.into())));
}

#[test]
fn f2_renames_across_files_and_undo_takes_it_back_everywhere() {
    let mut h = editor();
    caret_at(&mut h, MAIN, MAIN_SRC.find("twice").unwrap());
    h.key(Key::F2, Modifiers::NONE);
    h.idle();
    assert!(h.ui.rename.is_some(), "rename window open");
    // Replace the name and confirm with Enter.
    h.key(Key::A, Modifiers::COMMAND);
    h.type_text("double");
    h.idle();
    assert!(h.find_containing("3 occurrences in 2 files").is_some());
    h.key(Key::Enter, Modifiers::NONE);
    h.idle();
    assert!(h.ui.rename.is_none());
    let read = |h: &Harness, p: &str| std::fs::read_to_string(h.core.project_dir.join(p)).unwrap();
    assert!(read(&h, UTIL).contains("fn double(x: int)"));
    assert!(read(&h, MAIN).contains("util.double(n)"));
    assert_eq!(
        h.ui.scripts[MAIN].text,
        read(&h, MAIN),
        "the buffer follows"
    );
    // Ctrl+Z in the script undoes the whole rename, in both files.
    caret_at(&mut h, MAIN, 0);
    h.key(Key::Z, Modifiers::COMMAND);
    h.idle();
    assert_eq!(read(&h, UTIL), UTIL_SRC);
    assert_eq!(read(&h, MAIN), MAIN_SRC);
    assert_eq!(h.ui.scripts[MAIN].text, MAIN_SRC);
}

#[test]
fn a_local_rename_is_one_text_undo_step() {
    let mut h = editor();
    caret_at(&mut h, MAIN, MAIN_SRC.find("n = ").unwrap());
    super::code_nav::run(
        super::commands::Command::RenameSymbol,
        &h.ctx.clone(),
        &mut h.core,
        &mut h.ui,
        MAIN,
    );
    let dlg = h.ui.rename.as_mut().unwrap();
    dlg.input = "count".into();
    h.idle();
    h.key(Key::Enter, Modifiers::NONE);
    h.idle();
    let text = h.ui.scripts[MAIN].text.clone();
    assert!(
        text.contains("let count = ") && text.contains("twice(count)"),
        "{text}"
    );
    assert!(h.ui.scripts[MAIN].dirty(), "a buffer edit, not saved");
    h.key(Key::Z, Modifiers::COMMAND);
    h.idle();
    assert_eq!(h.ui.scripts[MAIN].text, MAIN_SRC);
}

#[test]
fn ctrl_g_goes_to_a_line_in_the_script_not_the_scene() {
    let mut h = editor();
    let entities = h.core.world.len();
    caret_at(&mut h, MAIN, 0);
    h.key(Key::G, Modifiers::COMMAND);
    h.idle();
    assert!(
        h.ui.scripts[MAIN].goto_line.is_some(),
        "the Go to Line bar opened"
    );
    assert_eq!(h.core.world.len(), entities, "no group was made");
    h.type_text("4");
    h.key(Key::Enter, Modifiers::NONE);
    h.idle();
    h.idle();
    assert!(h.ui.scripts[MAIN].goto_line.is_none());
    assert_eq!(
        super::script_editor::cursor_line(&h.ctx, &h.ui, MAIN),
        Some(4)
    );
    assert_eq!(
        h.ui.scripts[MAIN].text, MAIN_SRC,
        "Enter only jumps: the editor does not get it as a new line"
    );
    // Escape closes the bar without jumping or typing.
    h.key(Key::G, Modifiers::COMMAND);
    h.idle();
    h.type_text("2");
    h.key(Key::Escape, Modifiers::NONE);
    h.idle();
    h.idle();
    assert!(h.ui.scripts[MAIN].goto_line.is_none());
    assert_eq!(h.ui.scripts[MAIN].text, MAIN_SRC);
    assert_eq!(
        super::script_editor::cursor_line(&h.ctx, &h.ui, MAIN),
        Some(4)
    );
}

#[test]
fn undo_in_a_script_tab_never_reaches_the_scene() {
    let mut h = editor();
    // A scene change, then typing in the script.
    let before = h.core.world.len();
    h.core.create_entity("Box", None, None).unwrap();
    caret_at(&mut h, MAIN, MAIN_SRC.len());
    h.type_text("// x");
    h.idle();
    // Escape (focus stays) and a click on the tab's title both keep Undo
    // on the text.
    h.key(Key::Escape, Modifiers::NONE);
    h.key(Key::Z, Modifiers::COMMAND);
    h.idle();
    assert_eq!(h.ui.scripts[MAIN].text, MAIN_SRC);
    assert_eq!(h.core.world.len(), before + 1, "the scene kept its box");
    let title = h.find_containing("main.spk").expect("tab title");
    h.click(title.center());
    h.key(Key::Z, Modifiers::COMMAND);
    h.idle();
    assert_eq!(h.core.world.len(), before + 1);
    // The Edit menu says what Undo acts on.
    let label = super::script_editor::undo_menu_label(&h.ctx, &h.core, &h.ui, false);
    assert!(label.contains("main.spk"), "{label}");
}

#[test]
fn signature_help_shows_the_parameters_of_the_call_being_typed() {
    let mut h = editor();
    let at = MAIN_SRC.find("print(").unwrap();
    caret_at(&mut h, MAIN, at);
    h.type_text("util.twice(");
    h.idle();
    assert!(
        h.find_containing("twice(x: int) -> int").is_some(),
        "{:?}",
        h.texts_containing("twice")
    );
    h.key(Key::Escape, Modifiers::NONE);
    h.idle();
    assert!(h.find_containing("twice(x: int) -> int").is_none());
}

#[test]
fn same_named_functions_show_their_own_signature() {
    // `vec3(...)` is the language's constructor, not `tween.vec3` (whose
    // reference row has the same short name).
    let h = editor();
    let text = "export var spin: vec3 = vec3(0, 150, 0)\n\nfn on_update(dt: float) {\n    self.position = tween.vec3(vec3(0, 0, 0), spin, 0.5, \"linear\")\n}\n";
    let overrides = std::collections::HashMap::new();
    let sig_at = |needle: &str| {
        let at = text.find(needle).unwrap() + needle.len();
        super::code_nav::signature_at(&h.core, text, MAIN, &overrides, at, &mut None).unwrap()
    };
    let ctor = sig_at("vec3(0, 1");
    assert_eq!(ctor.label, "vec3(x: float, y: float, z: float) -> vec3");
    assert_eq!(ctor.active, 1, "the caret is in the second argument");
    let tween = sig_at("tween.vec3(vec3(0, 0, 0), sp");
    assert!(
        tween.label.starts_with("vec3(a: vec3, b: vec3, t: float"),
        "{}",
        tween.label
    );
    assert_eq!(tween.active, 1);
    // The reference lookups agree: a bare name never finds a module's
    // function, and a documented signature with another parameter count is
    // not taken for the checked one.
    assert_eq!(
        super::completion::api_entry("vec3").unwrap().detail,
        "(x: float, y: float, z: float) -> vec3"
    );
    assert!(super::completion::same_arity(
        "(a: vec3, b: vec3)",
        "lerp(vec3, vec3) -> vec3"
    ));
    assert!(!super::completion::same_arity(
        "(a: vec3, b: vec3, t: float, curve: str)",
        "vec3(float, float, float)"
    ));
    assert!(super::completion::same_arity(
        "(values...)",
        "print(int, int)"
    ));
    assert!(super::completion::same_arity("()", "stop()"));
}

#[test]
fn hover_describes_symbols_with_their_doc_comment() {
    let mut h = editor();
    let overrides = std::collections::HashMap::new();
    let doc = h.ui.scripts.get_mut(MAIN).unwrap();
    let at = MAIN_SRC.find("twice").unwrap();
    let info = super::code_nav::hover(&h.core, doc, MAIN, &overrides, at).unwrap();
    assert_eq!(info.detail, "fn twice(x: int) -> int");
    assert_eq!(info.doc.as_deref(), Some("Doubles a number."));
    assert_eq!(info.location.as_deref(), Some("scripts/util.spk:2"));
    let at = MAIN_SRC.find("print").unwrap();
    let info = super::code_nav::hover(&h.core, doc, MAIN, &overrides, at).unwrap();
    assert_eq!(info.kind, "built-in");
}

#[test]
fn engine_api_definitions_open_the_reference_at_their_row() {
    let mut h = editor();
    super::code_nav::open_api_doc(&mut h.ui, "audio.play");
    let viewer = h.ui.doc_viewer.as_ref().expect("docs open");
    let (b, r) = viewer.marked.expect("row marked");
    match &viewer.blocks[b] {
        super::doc_viewer::Block::Table(rows) => {
            assert!(rows[r][0].contains("audio.play("), "{:?}", rows[r])
        }
        other => panic!("{other:?}"),
    }
    let viewer = h.ui.doc_viewer.as_ref().unwrap();
    assert!(viewer.find_api("entity.position").is_some());
}
