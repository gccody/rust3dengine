//! End-to-end input routing tests: the whole editor layout runs with real
//! egui events (see [`super::harness`]), so these catch bugs that only show
//! up between panels — a near-miss click in the inspector handing scene
//! keys to Select All, a popup click falling through to the viewport, a
//! remapped key the menus do not show.

use egui::{Key, Modifiers, PointerButton, Pos2};
use ember_runtime::core::input::MouseButton;

use super::commands::Command;
use super::harness::Harness;
use super::keymap::parse_binding;
use super::state::Tab;

/// A point in the empty lower part of a panel (no widget there).
fn empty_spot(h: &Harness, tab: &Tab) -> Pos2 {
    let r = h.panel(tab);
    Pos2::new(r.center().x, r.max.y - 12.0)
}

fn status(h: &Harness) -> String {
    h.ui.status
        .as_ref()
        .map(|s| s.0.clone())
        .unwrap_or_default()
}

fn entity_count(h: &Harness) -> usize {
    h.core.active_world().entities().len()
}

fn harness_with_entities() -> Harness {
    let mut h = Harness::new();
    for name in ["Alpha", "Beta", "Gamma"] {
        h.core.create_entity(name, None, None).unwrap();
    }
    let first = h.core.active_world().entities()[0];
    h.core.selection.set(Some(first));
    h.idle();
    h.idle();
    h
}

#[test]
fn near_miss_in_the_inspector_keeps_scene_keys_away() {
    let mut h = harness_with_entities();
    let before = entity_count(&h);
    let mode = h.ui.gizmo_mode;
    // A click on the inspector's empty space: no widget takes it.
    let spot = empty_spot(&h, &Tab::Inspector);
    h.click(spot);
    assert_eq!(h.ui.focus.scope, Some(Tab::Inspector));
    assert!(h.ctx.memory(|m| m.focused()).is_none(), "no widget focused");
    h.key(Key::A, Modifiers::COMMAND);
    assert_eq!(h.core.selection.len(), 1, "Ctrl+A did not select all");
    // The refusal explains where the shortcut works.
    assert!(
        status(&h).contains("Scene view or the Hierarchy"),
        "{}",
        status(&h)
    );
    // Typing on: no viewport tool switches.
    h.key(Key::R, Modifiers::NONE);
    h.key(Key::W, Modifiers::NONE);
    assert_eq!(h.ui.gizmo_mode, mode);
    assert_eq!(entity_count(&h), before);

    // The hierarchy (even its empty space) owns the keyboard after a click.
    let spot = empty_spot(&h, &Tab::Hierarchy);
    h.click(spot);
    assert_eq!(h.ui.focus.scope, Some(Tab::Hierarchy));
    h.key(Key::A, Modifiers::COMMAND);
    assert_eq!(
        h.core.selection.len(),
        before,
        "Select All from the hierarchy"
    );
    // The select-all multi-edit is signalled in the inspector.
    h.idle();
    assert!(
        h.find_containing("are selected (Select All)").is_some(),
        "banner missing: {:?}",
        h.texts_containing("selected")
    );
}

/// After a value typed in an inspector field is committed with Enter, the
/// edit shortcuts act on the inspected object (Ctrl+D duplicates it, F
/// frames it, Delete deletes it) as in Unity; the tool keys and Select
/// All stay with the scene view and the hierarchy.
#[test]
fn edit_shortcuts_work_after_an_inspector_field_is_committed() {
    let mut h = harness_with_entities();
    let alpha = h.core.selection.primary().unwrap();
    let before = entity_count(&h);
    let mode = h.ui.gizmo_mode;
    let inspector = h.panel(&Tab::Inspector);
    let pos = h.find_in("Position", inspector).expect("position row");
    // The X field of the position row.
    let field = Pos2::new(inspector.max.x - 150.0, pos.center().y);
    h.click(field);
    h.idle();
    assert!(h.ctx.memory(|m| m.focused()).is_some(), "a field has focus");
    h.type_text("3");
    h.key(Key::Enter, Modifiers::NONE);
    h.idle();
    assert!(h.ctx.memory(|m| m.focused()).is_none(), "committed");
    assert_eq!(h.ui.focus.scope, Some(Tab::Inspector));
    // Off the scene view (over the inspector), as after typing.
    h.hover(field);
    h.key(Key::D, Modifiers::COMMAND);
    assert_eq!(entity_count(&h), before + 1, "Ctrl+D duplicated");
    let copy = h.core.selection.primary().unwrap();
    assert_ne!(copy, alpha);
    h.key(Key::A, Modifiers::COMMAND);
    assert_eq!(h.core.selection.len(), 1, "Select All stays with the scene");
    h.key(Key::R, Modifiers::NONE);
    assert_eq!(h.ui.gizmo_mode, mode, "tool keys stay with the scene");
    h.key(Key::Delete, Modifiers::NONE);
    assert_eq!(entity_count(&h), before, "Delete removed the copy");
    assert!(!h.core.active_world().contains(copy));
}

#[test]
fn hovering_the_scene_lends_it_the_keyboard() {
    let mut h = harness_with_entities();
    let spot = empty_spot(&h, &Tab::Inspector);
    h.click(spot);
    // Pointer over the viewport: its keys work although the inspector was
    // clicked last (like Blender's hover-to-focus).
    let centre = h.panel(&Tab::Scene).center();
    h.hover(centre);
    h.key(Key::A, Modifiers::COMMAND);
    assert_eq!(h.core.selection.len(), entity_count(&h));
}

#[test]
fn f5_plays_and_shift_f5_stops_from_a_focused_script() {
    let mut h = Harness::new();
    h.core
        .write_script("scripts/m.spk", "fn on_update(dt: float) {\n}\n", false)
        .unwrap();
    super::script_editor::open(&mut h.core, &mut h.ui, "scripts/m.spk");
    h.idle();
    h.idle();
    let line = h.find_containing("on_update").expect("script text drawn");
    h.click(line.center());
    let focused = h.ctx.memory(|m| m.focused()).expect("editor has focus");
    assert!(super::script_editor::owns_focus("scripts/m.spk", focused));
    h.key(Key::F5, Modifiers::NONE);
    assert!(h.core.is_playing(), "F5 played from the script editor");
    // The menus show both meanings of F5.
    h.click(h.find("Play").expect("Play menu").center());
    h.idle();
    assert!(
        h.texts_containing("F5").len() >= 2,
        "{:?}",
        h.texts_containing("F5")
    );
    h.key(Key::Escape, Modifiers::NONE);
    // Play brings the Scene view forward; go back to the script.
    super::script_editor::open(&mut h.core, &mut h.ui, "scripts/m.spk");
    h.idle();
    h.idle();
    h.click(line.center());
    assert!(!h.ui.game_input);
    h.key(Key::F5, Modifiers::SHIFT);
    assert!(!h.core.is_playing(), "Shift+F5 stopped play");
    // Shift+F5 never starts play.
    h.key(Key::F5, Modifiers::SHIFT);
    assert!(!h.core.is_playing());
    // The text was not touched by the function keys.
    assert_eq!(
        h.ui.scripts["scripts/m.spk"].text,
        "fn on_update(dt: float) {\n}\n"
    );
}

#[test]
fn ctrl_w_closes_the_active_script_tab() {
    let mut h = Harness::new();
    h.core
        .write_script("scripts/w.spk", "var n: int = 0\n", false)
        .unwrap();
    super::script_editor::open(&mut h.core, &mut h.ui, "scripts/w.spk");
    h.idle();
    h.idle();
    let tab = Tab::Script("scripts/w.spk".into());
    assert!(h.ui.dock.find_tab(&tab).is_some());
    let line = h.find_containing("var n").expect("script text drawn");
    h.click(line.center());
    h.key(Key::W, Modifiers::COMMAND);
    h.idle();
    assert!(h.ui.dock.find_tab(&tab).is_none(), "tab closed");
    assert!(!h.ui.scripts.contains_key("scripts/w.spk"));
}

#[test]
fn ctrl_w_asks_before_closing_an_unsaved_script() {
    let mut h = Harness::new();
    h.core
        .write_script("scripts/d.spk", "var n: int = 0\n", false)
        .unwrap();
    super::script_editor::open(&mut h.core, &mut h.ui, "scripts/d.spk");
    h.idle();
    h.idle();
    let line = h.find_containing("var n").expect("script text drawn");
    h.click(line.center());
    h.type_text("x");
    assert_ne!(h.ui.scripts["scripts/d.spk"].text, "var n: int = 0\n");
    h.key(Key::W, Modifiers::COMMAND);
    assert!(matches!(
        h.ui.dialog,
        Some(super::state::Dialog::CloseScript(_))
    ));
    assert!(h.ui.scripts.contains_key("scripts/d.spk"));
}

#[test]
fn a_remapped_shortcut_runs_and_every_menu_shows_it() {
    let mut h = Harness::new();
    let key = parse_binding("Ctrl+Alt+J").unwrap();
    h.ui.prefs.keymap.set(Command::PlayToggle, &[key]);
    h.idle();
    // The old binding is gone, the new one plays.
    h.key(Key::P, Modifiers::COMMAND);
    assert!(!h.core.is_playing());
    h.key(Key::J, Modifiers::COMMAND | Modifiers::ALT);
    assert!(h.core.is_playing());
    h.key(Key::J, Modifiers::COMMAND | Modifiers::ALT);
    assert!(!h.core.is_playing());
    // The Play menu shows the effective binding (as the platform writes it:
    // `Ctrl+Alt+J`, or `⌥⌘J` on a Mac).
    h.click(h.find("Play").expect("Play menu").center());
    h.idle();
    let label = h.ctx.format_shortcut(&key);
    assert!(
        h.find(&label).is_some(),
        "{label}: {:?}",
        h.texts_containing("J")
    );
    let old = h
        .ctx
        .format_shortcut(&egui::KeyboardShortcut::new(Modifiers::COMMAND, Key::P));
    // Exactly: on a Mac `⇧⌘P` (another command) contains `⌘P`.
    assert!(h.find(&old).is_none(), "{old} still shown");
}

fn view_label() -> String {
    format!("{}  View", super::icons::EYE)
}

/// Opens the scene view's View menu (unless a popup is already open).
fn open_view_menu(h: &mut Harness) {
    if !egui::Popup::is_any_open(&h.ctx) {
        let view = h.find(&view_label()).expect("View menu button");
        h.click(view.center());
        h.idle();
    }
    assert!(egui::Popup::is_any_open(&h.ctx), "View menu open");
}

/// Opens the View menu's Render mode submenu.
fn open_render_modes(h: &mut Harness) {
    open_view_menu(h);
    // The viewport's view-mode chip names the current mode, so one name alone does not
    // show the submenu is open.
    if h.find("Normals").is_none() || h.find("Wireframe").is_none() {
        let sub = h
            .find_containing("Render mode")
            .expect("Render mode submenu");
        h.hover(sub.center());
        h.click(sub.center());
        h.idle();
    }
}

fn picks(h: &Harness) -> usize {
    h.ui.actions
        .iter()
        .filter(|a| matches!(a, super::state::Action::Pick { .. }))
        .count()
}

#[test]
fn a_click_in_the_view_menu_does_not_reach_the_scene() {
    let mut h = harness_with_entities();
    // A click on the scene asks the renderer to pick (the app loop runs the
    // pick); check that first, so the assertions below mean something.
    let empty = h.panel(&Tab::Scene).center();
    h.click(empty);
    assert_eq!(picks(&h), 1, "a scene click picks");
    h.ui.actions.clear();

    open_render_modes(&mut h);
    let normals = h
        .find("Normals")
        .unwrap_or_else(|| panic!("render modes listed: {:?}", h.texts_containing("i")));
    h.click(normals.center());
    h.idle();
    let normals_index = ember_runtime::renderer::DebugView::ALL
        .iter()
        .position(|v| *v == ember_runtime::renderer::DebugView::Normals)
        .unwrap();
    assert_eq!(usize::from(h.ui.view.debug_view), normals_index);
    assert_eq!(picks(&h), 0, "the menu click did not reach the scene");

    // A checkbox in the menu does not either.
    open_view_menu(&mut h);
    let grid = h.find("Grid").expect("grid toggle");
    let was = h.ui.view.grid;
    h.click(grid.center());
    assert_ne!(h.ui.view.grid, was);
    assert_eq!(picks(&h), 0, "the checkbox click did not reach the scene");
    // A fast click (press and release in one frame) on an item neither.
    open_render_modes(&mut h);
    let wire = h.find("Wireframe").expect("render modes listed");
    h.quick_click(wire.center());
    h.idle();
    assert_eq!(picks(&h), 0, "the fast click did not reach the scene");
    open_view_menu(&mut h);
    // Nor does the click that closes the menu outside it.
    h.click(empty);
    h.idle();
    assert_eq!(picks(&h), 0, "closing click picks nothing");
}

#[test]
fn the_click_that_captures_the_game_input_is_swallowed() {
    let mut h = Harness::new();
    // Something the click could have picked.
    h.core.create_entity("Cube", None, None).unwrap();
    h.core.start_play().unwrap();
    h.idle();
    assert!(!h.ui.game_input);
    let selection = h.core.selection.ids().to_vec();
    let centre = h.panel(&Tab::Scene).center();
    h.hover(centre);
    h.press_at(centre, PointerButton::Primary);
    assert!(h.ui.game_input, "the press captured input");
    let input = &h.core.play.as_ref().unwrap().sim.state.input;
    assert!(
        !input.mouse_pressed(MouseButton::Left) && !input.mouse_down(MouseButton::Left),
        "the game did not see the focus click"
    );
    h.release_at(centre, PointerButton::Primary);
    let input = &h.core.play.as_ref().unwrap().sim.state.input;
    assert!(!input.mouse_released(MouseButton::Left), "nor its release");
    assert_eq!(
        h.core.selection.ids().to_vec(),
        selection,
        "nothing was picked"
    );
    // The next click is the game's.
    h.press_at(centre, PointerButton::Primary);
    let input = &h.core.play.as_ref().unwrap().sim.state.input;
    assert!(
        input.mouse_pressed(MouseButton::Left),
        "the game saw the second click"
    );
    h.release_at(centre, PointerButton::Primary);
}

#[test]
fn clicking_into_a_script_takes_the_keyboard_back_from_the_game() {
    let mut h = Harness::new();
    h.core
        .write_script("scripts/s.spk", "var n: int = 0\n", false)
        .unwrap();
    h.core.start_play().unwrap();
    super::script_editor::open(&mut h.core, &mut h.ui, "scripts/s.spk");
    h.idle();
    h.idle();
    // The script shares the Scene view's leaf: bring the Scene back and
    // give the game the input.
    h.ui.focus_tab(Tab::Scene);
    h.idle();
    h.idle();
    let centre = h.panel(&Tab::Scene).center();
    h.click(centre);
    assert!(h.ui.game_input);
    // Click the script's tab title, then its text, and save.
    let title = h.find_containing("s.spk").expect("script tab title");
    h.click(title.center());
    assert!(
        !h.ui.game_input,
        "the click on the tab took the keyboard back"
    );
    h.idle();
    let line = h.find_containing("var n").expect("script text");
    h.click(line.center());
    h.key(Key::End, Modifiers::NONE);
    h.type_text(" // edited");
    h.key(Key::S, Modifiers::COMMAND);
    let saved = std::fs::read_to_string(h.core.project_dir.join("scripts/s.spk")).unwrap();
    assert!(
        saved.contains("// edited"),
        "Ctrl+S saved the script: {saved:?}"
    );
    let input = &h.core.play.as_ref().unwrap().sim.state.input;
    assert!(
        !input.key_down(ember_runtime::core::input::Key::S),
        "the game never saw the S"
    );
}

#[test]
fn save_saves_the_active_document_and_save_all_saves_everything() {
    let mut h = Harness::new();
    h.core
        .write_script("scripts/s.spk", "var n: int = 0\n", false)
        .unwrap();
    h.core.create_entity("Edited", None, None).unwrap();
    assert!(h.core.has_unsaved_changes());
    super::script_editor::open(&mut h.core, &mut h.ui, "scripts/s.spk");
    h.idle();
    h.idle();
    let line = h.find_containing("var n").expect("script text");
    h.click(line.center());
    h.key(Key::End, Modifiers::NONE);
    h.type_text(" // edited");
    // Ctrl+S in the script saves the script only.
    h.key(Key::S, Modifiers::COMMAND);
    let saved = std::fs::read_to_string(h.core.project_dir.join("scripts/s.spk")).unwrap();
    assert!(saved.contains("// edited"), "{saved:?}");
    assert!(
        h.core.has_unsaved_changes(),
        "Save in a script tab left the scene alone"
    );
    h.idle();
    assert!(
        h.find_containing("scene has unsaved changes").is_some(),
        "the status bar says the scene is unsaved"
    );
    assert!(
        h.find_containing("Ctrl+Alt+S: Save All").is_some(),
        "the note names the Save All key"
    );
    // Save All (Ctrl+Alt+S) saves the scene and any modified script.
    h.type_text(" again");
    h.key(Key::S, Modifiers::COMMAND | Modifiers::ALT);
    assert!(!h.core.has_unsaved_changes(), "Save All saved the scene");
    let saved = std::fs::read_to_string(h.core.project_dir.join("scripts/s.spk")).unwrap();
    assert!(
        saved.contains("again"),
        "Save All saved the script: {saved:?}"
    );
    assert!(super::script_editor::dirty_scripts(&h.ui).is_empty());
    h.idle();
    assert!(h.find_containing("scene has unsaved changes").is_none());
    // Ctrl+S with the Scene view focused saves the scene.
    h.core.create_entity("Edited again", None, None).unwrap();
    h.ui.focus_tab(Tab::Scene);
    h.idle();
    h.idle();
    assert!(
        h.find_containing("scene has unsaved changes").is_none(),
        "no note outside script tabs"
    );
    h.key(Key::S, Modifiers::COMMAND);
    assert!(!h.core.has_unsaved_changes(), "Ctrl+S saved the scene");
}

/// Opens `scripts/e.spk` with `text`, focuses the editor and starts a new
/// line after the first one.
fn script_at_end(text: &str) -> Harness {
    let mut h = Harness::new();
    h.core.write_script("scripts/e.spk", text, false).unwrap();
    super::script_editor::open(&mut h.core, &mut h.ui, "scripts/e.spk");
    h.idle();
    h.idle();
    let line = h.find_containing("var n").expect("script text drawn");
    h.click(line.center());
    h.key(Key::End, Modifiers::NONE);
    h.key(Key::Enter, Modifiers::NONE);
    h
}

fn type_chars(h: &mut Harness, text: &str) {
    for c in text.chars() {
        h.type_text(&c.to_string());
    }
}

fn script_text(h: &Harness) -> String {
    h.ui.scripts["scripts/e.spk"].text.clone()
}

#[test]
fn tab_completes_a_typed_prefix_and_enter_stays_a_newline() {
    let mut h = script_at_end("var n: int = 0\n");
    type_chars(&mut h, "ret");
    assert!(
        h.ui.scripts["scripts/e.spk"].completion.is_some(),
        "list shown"
    );
    h.key(Key::Tab, Modifiers::NONE);
    assert_eq!(script_text(&h), "var n: int = 0\nreturn\n");
    // Enter without picking an item in the list types a newline.
    let mut h = script_at_end("var n: int = 0\n");
    type_chars(&mut h, "ret");
    assert!(h.ui.scripts["scripts/e.spk"].completion.is_some());
    h.key(Key::Enter, Modifiers::NONE);
    let t = script_text(&h);
    assert!(
        t.starts_with("var n: int = 0\nret\n") && !t.contains("return"),
        "{t:?}"
    );
    // After choosing with the arrows, Enter takes the item.
    let mut h = script_at_end("var n: int = 0\n");
    type_chars(&mut h, "ret");
    h.key(Key::ArrowDown, Modifiers::NONE);
    h.key(Key::ArrowUp, Modifiers::NONE);
    h.key(Key::Enter, Modifiers::NONE);
    assert_eq!(script_text(&h), "var n: int = 0\nreturn\n");
}

#[test]
fn enter_after_a_complete_word_is_a_newline() {
    let mut h = script_at_end("var n: int = 0\n");
    type_chars(&mut h, "return");
    h.key(Key::Enter, Modifiers::NONE);
    assert_eq!(script_text(&h), "var n: int = 0\nreturn\n\n");
}

#[test]
fn the_shortcut_editor_lists_bindings_on_one_line() {
    let mut h = Harness::new();
    h.ui.dialog = Some(super::state::Dialog::Shortcuts);
    h.idle();
    h.idle();
    let label = h
        .ctx
        .format_shortcut(&egui::KeyboardShortcut::new(Modifiers::COMMAND, Key::S));
    let save = h.find(&label).expect("Save binding shown");
    assert!(save.height() < 24.0, "binding wrapped: {save:?}");
    assert!(save.width() > save.height(), "binding wrapped: {save:?}");
}

// ------------------------------------------------- review regressions

fn select_all_count(h: &Harness) -> usize {
    h.core.selection.len()
}

#[test]
fn a_window_over_the_scene_does_not_take_the_scene_keys() {
    let mut h = harness_with_entities();
    let before = entity_count(&h);
    // The floating documentation window (docked is the default).
    h.ui.prefs.docs_docked = false;
    super::doc_viewer::open(&mut h.ui, "getting-started.md");
    h.idle();
    h.idle();
    let scene = h.panel(&Tab::Scene);
    // The documentation window covers the middle of the scene view.
    let covered = scene.center();
    assert!(
        h.find_containing("Documentation")
            .is_some_and(|t| t.min.y < covered.y),
        "doc window drawn"
    );
    h.click(covered);
    assert_eq!(h.ui.focus.scope, None, "the window has the keyboard");
    h.key(Key::A, Modifiers::COMMAND);
    assert_eq!(select_all_count(&h), 1, "no Select All from the window");
    h.key(Key::Delete, Modifiers::NONE);
    assert_eq!(entity_count(&h), before, "nothing deleted");

    // The scene keeps its keyboard when clicked beside the window, but
    // hovering the window does not lend the window's keys to the scene.
    let beside = Pos2::new(scene.min.x + 20.0, scene.center().y);
    h.click(beside);
    assert_eq!(h.ui.focus.scope, Some(Tab::Scene));
    h.hover(covered);
    h.key(Key::C, Modifiers::COMMAND);
    assert!(
        h.clipboard.is_empty(),
        "Ctrl+C over the window copied nothing"
    );
    h.key(Key::A, Modifiers::COMMAND);
    assert_eq!(select_all_count(&h), 1);
    h.hover(beside);
    h.key(Key::A, Modifiers::COMMAND);
    assert_eq!(
        select_all_count(&h),
        before,
        "the scene's own keys still work"
    );
}

#[test]
fn an_undocked_inspector_over_the_scene_owns_its_clicks() {
    let mut h = harness_with_entities();
    let scene = h.panel(&Tab::Scene);
    let rect = egui::Rect::from_min_size(
        scene.center() - egui::vec2(200.0, 150.0),
        egui::vec2(400.0, 300.0),
    );
    h.undock(&Tab::Inspector, rect);
    let spot = empty_spot(&h, &Tab::Inspector);
    assert!(scene.contains(spot), "the window floats over the scene");
    h.click(spot);
    assert_eq!(h.ui.focus.scope, Some(Tab::Inspector));
    h.key(Key::A, Modifiers::COMMAND);
    assert_eq!(select_all_count(&h), 1, "Ctrl+A did not select all");
    assert!(status(&h).contains("Inspector"), "{}", status(&h));
}

#[test]
fn an_undocked_hierarchy_takes_the_keyboard() {
    let mut h = harness_with_entities();
    let before = entity_count(&h);
    let assets = h.panel(&Tab::Assets);
    let rect = egui::Rect::from_min_size(
        egui::pos2(assets.min.x + 40.0, assets.max.y - 520.0),
        egui::vec2(360.0, 500.0),
    );
    h.undock(&Tab::Hierarchy, rect);
    let window = h.panel(&Tab::Hierarchy);
    let alpha = h.find_in("Alpha", window).expect("row drawn in the window");
    h.click(alpha.center());
    assert_eq!(h.ui.focus.scope, Some(Tab::Hierarchy));
    let alpha_id = h.core.selection.primary().unwrap();
    assert_eq!(h.core.active_world().name(alpha_id), "Alpha");
    // Arrows move the selection, Delete deletes.
    h.key(Key::ArrowDown, Modifiers::NONE);
    let beta = h.core.selection.primary().unwrap();
    assert_eq!(h.core.active_world().name(beta), "Beta");
    h.key(Key::Delete, Modifiers::NONE);
    assert_eq!(entity_count(&h), before - 1, "{}", status(&h));
}

#[test]
fn enter_in_the_same_frame_as_the_last_letter() {
    // `retur` + `n` and Enter in one frame: the word is complete, so a
    // newline, and the letter lands before it.
    let mut h = script_at_end("var n: int = 0\n");
    type_chars(&mut h, "retur");
    assert!(h.ui.scripts["scripts/e.spk"].completion.is_some());
    h.burst(vec![
        egui::Event::Text("n".into()),
        Harness::key_event(Key::Enter, Modifiers::NONE),
    ]);
    assert_eq!(script_text(&h), "var n: int = 0\nreturn\n\n");
    // `ret` + `u` and Tab in one frame: still a prefix, so Tab completes.
    let mut h = script_at_end("var n: int = 0\n");
    type_chars(&mut h, "ret");
    h.burst(vec![
        egui::Event::Text("u".into()),
        Harness::key_event(Key::Tab, Modifiers::NONE),
    ]);
    assert_eq!(script_text(&h), "var n: int = 0\nreturn\n");
}

#[test]
fn the_recorder_refuses_a_key_a_debugger_command_uses() {
    let mut h = Harness::new();
    h.ui.dialog = Some(super::state::Dialog::Shortcuts);
    h.idle();
    h.ui.keymap_edit.capture = Some(super::keymap_ui::Capture {
        cmd: Command::ToggleGrid,
        replace: None,
    });
    h.key(Key::F9, Modifiers::NONE);
    let pending = h.ui.keymap_edit.pending.clone().expect("asks first");
    assert_eq!(pending.users.commands, vec![Command::DebugToggleBreakpoint]);
    // A clipboard chord is refused with an explanation.
    h.ui.keymap_edit.pending = None;
    h.ui.keymap_edit.capture = Some(super::keymap_ui::Capture {
        cmd: Command::ToggleGrid,
        replace: None,
    });
    h.key(Key::C, Modifiers::COMMAND);
    assert!(h.ui.keymap_edit.capture.is_some(), "still recording");
    h.idle();
    assert!(
        h.find_containing("system clipboard key").is_some(),
        "{:?}",
        h.ui.keymap_edit.refused
    );
}

#[test]
fn clipboard_chords_run_what_the_keymap_binds() {
    let mut h = harness_with_entities();
    let before = entity_count(&h);
    h.click(h.panel(&Tab::Scene).center());
    // Default: Ctrl+C copies, Ctrl+V pastes (as egui-winit reports them:
    // clipboard events, no key presses).
    h.key(Key::C, Modifiers::COMMAND);
    assert!(!h.clipboard.is_empty(), "copied");
    h.key(Key::V, Modifiers::COMMAND);
    assert_eq!(entity_count(&h), before + 1, "pasted");
    // Unbound Copy: Ctrl+C does nothing.
    h.ui.prefs.keymap.set(Command::Copy, &[]);
    h.clipboard.clear();
    h.ui.clipboard = None;
    h.idle();
    h.key(Key::C, Modifiers::COMMAND);
    assert!(h.clipboard.is_empty(), "unbound Copy did not copy");
    assert!(h.ui.clipboard.is_none());
    // A command bound to Ctrl+C runs instead.
    h.ui.prefs
        .keymap
        .set(Command::Frame, &[parse_binding("Ctrl+C").unwrap()]);
    h.idle();
    h.ui.actions.clear();
    h.key(Key::C, Modifiers::COMMAND);
    assert!(
        h.ui.actions
            .iter()
            .any(|a| matches!(a, super::state::Action::FrameSelection)),
        "Frame ran from Ctrl+C"
    );
}

/// Ctrl+V runs Paste through the keymap, and Paste then checks what the
/// system clipboard holds: text copied in another program since the entity
/// copy is not mistaken for those entities.
#[test]
fn ctrl_v_pastes_through_the_keymap_and_only_entities() {
    let mut h = harness_with_entities();
    let before = entity_count(&h);
    h.click(h.panel(&Tab::Scene).center());
    h.key(Key::C, Modifiers::COMMAND);
    assert!(h.ui.clipboard.is_some(), "copied");
    // Something else lands on the system clipboard.
    h.clipboard = "hello from a browser".into();
    h.key(Key::V, Modifiers::COMMAND);
    assert_eq!(entity_count(&h), before, "nothing pasted");
    h.idle();
    assert!(h.find_containing("no entities to paste").is_some());
    // Entities on the system clipboard paste again.
    h.key(Key::C, Modifiers::COMMAND);
    h.key(Key::V, Modifiers::COMMAND);
    assert_eq!(entity_count(&h), before + 1, "pasted");
    // Unbound Paste: Ctrl+V does nothing, even with entities to paste.
    h.ui.prefs.keymap.set(Command::Paste, &[]);
    h.idle();
    h.key(Key::V, Modifiers::COMMAND);
    assert_eq!(entity_count(&h), before + 1, "unbound Paste did not paste");
}

#[test]
fn the_keyboard_leaves_a_closed_script_tab() {
    let mut h = Harness::new();
    h.core
        .write_script("scripts/w.spk", "var n: int = 0\n", false)
        .unwrap();
    super::script_editor::open(&mut h.core, &mut h.ui, "scripts/w.spk");
    h.idle();
    h.idle();
    let tab = Tab::Script("scripts/w.spk".into());
    let line = h.find_containing("var n").expect("script text drawn");
    h.click(line.center());
    assert_eq!(h.ui.focus.scope, Some(tab.clone()));
    h.key(Key::W, Modifiers::COMMAND);
    h.idle();
    assert!(h.ui.dock.find_tab(&tab).is_none());
    let scope = h.ui.focus.scope.clone().expect("a panel has the keyboard");
    assert!(h.ui.dock.find_tab(&scope).is_some(), "{scope:?} is open");
    assert_ne!(super::focus::scope_name(&h.ui), "script editor");
    // Maximizing hides the other panels: the keyboard follows.
    let spot = empty_spot(&h, &Tab::Inspector);
    h.click(spot);
    super::commands::run(
        Command::ToggleMaximize,
        &h.ctx.clone(),
        &mut h.core,
        &mut h.ui,
    );
    h.idle();
    assert_eq!(h.ui.focus.scope, Some(Tab::Scene));
}

#[test]
fn close_tab_needs_its_exact_keys_and_never_eats_typing() {
    let mut h = Harness::new();
    h.core
        .write_script("scripts/x.spk", "var n: int = 0\n", false)
        .unwrap();
    super::script_editor::open(&mut h.core, &mut h.ui, "scripts/x.spk");
    h.idle();
    h.idle();
    let tab = Tab::Script("scripts/x.spk".into());
    let line = h.find_containing("var n").expect("script text drawn");
    h.click(line.center());
    // Ctrl+Shift+W is not Ctrl+W.
    h.key(Key::W, Modifiers::COMMAND | Modifiers::SHIFT);
    h.idle();
    assert!(
        h.ui.dock.find_tab(&tab).is_some(),
        "Ctrl+Shift+W kept the tab"
    );
    // A plain key bound to Close Script Tab types in the script instead.
    h.ui.prefs
        .keymap
        .set(Command::CloseTab, &[parse_binding("Q").unwrap()]);
    h.idle();
    h.burst(vec![
        Harness::key_event(Key::Q, Modifiers::NONE),
        egui::Event::Text("q".into()),
    ]);
    h.idle();
    assert!(h.ui.dock.find_tab(&tab).is_some(), "typing q kept the tab");
    assert!(h.ui.scripts["scripts/x.spk"].text.contains('q'));
}

#[test]
fn hierarchy_keys_follow_the_keymap() {
    let mut h = harness_with_entities();
    h.ui.prefs
        .keymap
        .set(Command::Rename, &[parse_binding("F4").unwrap()]);
    h.idle();
    let window = h.panel(&Tab::Hierarchy);
    let alpha = h.find_in("Alpha", window).expect("row drawn");
    h.click(alpha.center());
    h.key(Key::F2, Modifiers::NONE);
    assert!(h.ui.renaming.is_none(), "F2 no longer renames");
    h.key(Key::F4, Modifiers::NONE);
    assert!(h.ui.renaming.is_some(), "the remapped key renames");
}

#[test]
fn view_keys_follow_the_keymap_and_the_scene_scope() {
    use super::view_tools::ViewCmd;
    use crate::camera::AxisView;
    let mut h = harness_with_entities();
    let saved = |h: &Harness| h.core.viewport_state().bookmarks[0].is_some();
    // The inspector has the keyboard: camera keys leave the scene alone.
    let spot = empty_spot(&h, &Tab::Inspector);
    h.click(spot);
    h.key(Key::Num1, Modifiers::COMMAND);
    h.key(Key::J, Modifiers::ALT);
    assert!(!saved(&h), "Ctrl+1 from the inspector saved a view");
    assert!(!h.core.editor_camera.ortho, "Alt+J from the inspector");
    assert!(
        status(&h).contains("Scene view or the Hierarchy"),
        "{}",
        status(&h)
    );
    // Over the scene view they work.
    let centre = h.panel(&Tab::Scene).center();
    h.hover(centre);
    h.key(Key::Num1, Modifiers::COMMAND);
    assert!(saved(&h), "Ctrl+1 saves view 1");
    h.key(Key::J, Modifiers::ALT);
    assert_eq!(h.core.editor_camera.axis_view(), Some(AxisView::Top));
    h.key(Key::G, Modifiers::ALT);
    assert!(!h.core.editor_camera.ortho, "Alt+G back to perspective");
    // Remapped: the old key is free, the new one works, and the binding is
    // stored under the command's own id.
    let top = Command::View(ViewCmd::Axis(AxisView::Top));
    let key = parse_binding("Ctrl+Alt+U").unwrap();
    h.ui.prefs.keymap.set(top, &[key]);
    h.idle();
    h.key(Key::J, Modifiers::ALT);
    assert!(!h.core.editor_camera.ortho, "the old Alt+J still works");
    h.key(Key::U, Modifiers::COMMAND | Modifiers::ALT);
    assert_eq!(h.core.editor_camera.axis_view(), Some(AxisView::Top));
    let json = serde_json::to_string(&h.ui.prefs.keymap).unwrap();
    assert!(json.contains("\"view_top\""), "{json}");
    assert!(!json.contains("\"view\""), "{json}");
}

#[test]
fn a_rebound_deselect_key_ends_the_ruler() {
    let mut h = harness_with_entities();
    let centre = h.panel(&Tab::Scene).center();
    h.hover(centre);
    h.key(Key::M, Modifiers::NONE);
    assert!(h.ui.view_tools.ruler_on, "M starts the ruler");
    let q = parse_binding("Ctrl+Alt+Q").unwrap();
    h.ui.prefs.keymap.set(Command::Deselect, &[q]);
    h.idle();
    h.key(Key::Escape, Modifiers::NONE);
    assert!(h.ui.view_tools.ruler_on, "Escape is no longer Deselect");
    h.key(Key::Q, Modifiers::COMMAND | Modifiers::ALT);
    assert!(!h.ui.view_tools.ruler_on, "the Deselect key ends the ruler");
    assert_eq!(h.core.selection.len(), 1, "the selection survives");
}

const COUNTER: &str = "var count: int = 0\nfn on_update(dt: float) {\n    count = count + 1\n}\n";

/// A script whose `on_update` hits a breakpoint on line 3, on an entity,
/// with play running and the game holding the keyboard.
fn game_with_breakpoint() -> Harness {
    let mut h = Harness::new();
    h.core
        .write_script("scripts/c.spk", COUNTER, false)
        .unwrap();
    let id = h.core.create_entity("Counter", None, None).unwrap();
    h.core
        .edit("script", |w, _| {
            w.insert(id, ember_runtime::core::Script::new("scripts/c.spk"))
                .map_err(|e| crate::core::EditorError::Invalid(e.to_string()))
        })
        .unwrap();
    h.core.toggle_breakpoint("scripts/c.spk", 3).unwrap();
    h.core.start_play().unwrap();
    h.idle();
    let centre = h.panel(&Tab::Scene).center();
    h.click(centre);
    assert!(h.ui.game_input, "the click gave the game the keyboard");
    h
}

/// Events as egui-winit reports a held letter: the press with its text,
/// then auto-repeats, each with its text again.
fn held(key: Key, text: &str, repeat: bool) -> Vec<egui::Event> {
    vec![
        egui::Event::Key {
            key,
            physical_key: None,
            pressed: true,
            repeat,
            modifiers: Modifiers::NONE,
        },
        egui::Event::Text(text.into()),
    ]
}

fn key_up(key: Key) -> egui::Event {
    egui::Event::Key {
        key,
        physical_key: None,
        pressed: false,
        repeat: false,
        modifiers: Modifiers::NONE,
    }
}

#[test]
fn a_held_game_key_never_types_into_the_script_a_breakpoint_opens() {
    let mut h = game_with_breakpoint();
    // W goes down while the game has the keyboard.
    h.burst(held(Key::W, "w", false));
    {
        let input = &h.core.play.as_ref().unwrap().sim.state.input;
        assert!(input.key_down(ember_runtime::core::input::Key::W));
    }
    // The breakpoint fires; the editor reveals the script while the key
    // keeps auto-repeating.
    h.core.tick(1.0 / 60.0);
    assert!(h.core.is_debug_paused());
    for _ in 0..20 {
        h.burst(held(Key::W, "w", true));
    }
    assert!(!h.ui.game_input, "the debugger took the keyboard");
    assert!(h.ui.scripts.contains_key("scripts/c.spk"), "script open");
    assert_eq!(h.ui.scripts["scripts/c.spk"].text, COUNTER, "no w typed");
    // Releasing W ends the swallowing.
    h.burst(vec![key_up(Key::W)]);
    // The script was shown, not focused: a key pressed now for the game
    // (W again, the user not yet aware of the pause) types nothing.
    let editor = super::script_editor::editor_id("scripts/c.spk");
    assert!(
        !h.ctx.memory(|m| m.has_focus(editor)),
        "the debugger does not give the code the keyboard"
    );
    h.burst(held(Key::W, "w", false));
    h.burst(vec![key_up(Key::W)]);
    assert_eq!(h.ui.scripts["scripts/c.spk"].text, COUNTER, "no w typed");
    // The user clicks into the code: now typing edits it, and one Ctrl+Z
    // takes the edit back out.
    let code = h.panel(&Tab::Script("scripts/c.spk".into()));
    h.click(code.center());
    assert!(
        h.ctx.memory(|m| m.has_focus(editor)),
        "the click focused it"
    );
    h.burst(held(Key::X, "x", false));
    let text = h.ui.scripts["scripts/c.spk"].text.clone();
    assert_eq!(
        text.replacen('x', "", 1),
        COUNTER,
        "typing works after a click: {text}"
    );
    h.key(Key::Z, Modifiers::COMMAND);
    assert_eq!(
        h.ui.scripts["scripts/c.spk"].text, COUNTER,
        "the first keystroke after focusing is undoable"
    );
}

#[test]
fn f5_continues_from_a_breakpoint_in_every_preset() {
    use super::keymap::KeymapPreset;
    for preset in KeymapPreset::ALL {
        let mut h = game_with_breakpoint();
        h.ui.prefs.keymap.switch_preset(preset);
        h.idle();
        h.core.tick(1.0 / 60.0);
        assert!(h.core.is_debug_paused(), "{preset:?}");
        h.idle();
        // (Off, so the next frame does not stop at it again.)
        h.core.toggle_breakpoint("scripts/c.spk", 3).unwrap();
        h.key(Key::F5, Modifiers::NONE);
        assert!(!h.core.is_debug_paused(), "{preset:?}: F5 continued");
        assert!(h.core.is_playing(), "{preset:?}: F5 did not stop the game");
    }
}

fn game_key_down(h: &Harness) -> bool {
    h.core
        .play
        .as_ref()
        .unwrap()
        .sim
        .state
        .input
        .key_down(ember_runtime::core::input::Key::W)
}

#[test]
fn a_game_key_released_while_paused_is_not_stuck_after_continue() {
    let mut h = game_with_breakpoint();
    h.burst(held(Key::W, "w", false));
    h.core.tick(1.0 / 60.0);
    assert!(h.core.is_debug_paused());
    h.burst(held(Key::W, "w", true));
    assert!(!game_key_down(&h), "the pause released the game's keys");
    // The user lets go of W while reading the script, then continues.
    h.burst(vec![key_up(Key::W)]);
    h.core.toggle_breakpoint("scripts/c.spk", 3).unwrap();
    h.core
        .debug_resume(crate::core::DebugAction::Continue)
        .unwrap();
    h.idle();
    h.idle();
    assert!(h.ui.game_input, "the game has the keyboard again");
    assert!(!game_key_down(&h));
}

#[test]
fn a_game_key_held_through_continue_is_released_in_the_game() {
    let mut h = game_with_breakpoint();
    h.burst(held(Key::W, "w", false));
    h.core.tick(1.0 / 60.0);
    assert!(h.core.is_debug_paused());
    h.burst(held(Key::W, "w", true));
    // While paused, the held W does not fly the scene camera either.
    assert!(!h.ctx.input(|i| i.key_down(Key::W)));
    h.core.toggle_breakpoint("scripts/c.spk", 3).unwrap();
    h.core
        .debug_resume(crate::core::DebugAction::Continue)
        .unwrap();
    h.idle();
    h.burst(held(Key::W, "w", true));
    assert!(h.ui.game_input);
    // The pause released W in the game; auto-repeats do not press it again.
    assert!(!game_key_down(&h));
    // Pressed again in the scene view after Continue, then released: the
    // release arrives (the guard filters nothing while the game has the
    // keyboard).
    h.ui.focus_tab(Tab::Scene);
    h.idle();
    h.burst(vec![key_up(Key::W)]);
    h.burst(held(Key::W, "w", false));
    assert!(game_key_down(&h), "a new press reaches the game");
    h.burst(vec![key_up(Key::W)]);
    h.idle();
    assert!(!game_key_down(&h), "the release reached the game");
}

#[test]
fn per_draw_timing_toggles_from_the_palette_and_shows_the_statistics() {
    let mut h = Harness::new();
    assert!(!h.ui.view.draw_timing && !h.ui.view.stats);
    let ctx = h.ctx.clone();
    super::commands::run(Command::ToggleDrawTiming, &ctx, &mut h.core, &mut h.ui);
    assert!(
        h.ui.view.draw_timing && h.ui.view.stats,
        "timings show in the statistics"
    );
    super::commands::run(Command::ToggleDrawTiming, &ctx, &mut h.core, &mut h.ui);
    assert!(!h.ui.view.draw_timing);
    assert!(h.ui.view.stats, "the statistics stay");
    h.idle();
}

/// F2 over the scene view while a hierarchy search hides the selection:
/// the search is cleared so the row shows its rename field, and what is
/// typed next (Ctrl+A to select the old name, Shift+R for a capital R) is
/// the name, never Select All or the modal scale of the scene.
#[test]
fn f2_with_a_filtered_hierarchy_renames_and_keeps_keys_from_the_scene() {
    let mut h = harness_with_entities();
    let alpha = h.core.selection.primary().unwrap();
    h.ui.hierarchy.filter = "Gamma".into();
    h.idle();
    let centre = h.panel(&Tab::Scene).center();
    h.hover(centre);
    h.key(Key::F2, Modifiers::NONE);
    assert!(h.ui.renaming.is_some(), "renaming");
    assert!(h.ui.hierarchy.filter.is_empty(), "the search was cleared");
    // Keys typed right away, before the field has appeared.
    h.key(Key::A, Modifiers::COMMAND);
    assert_eq!(h.core.selection.len(), 1, "Ctrl+A did not select the scene");
    h.idle();
    h.idle();
    assert!(h.ctx.memory(|m| m.focused()).is_some(), "the row's field");
    h.key(Key::A, Modifiers::COMMAND);
    h.burst(vec![
        egui::Event::ModifiersChanged(Modifiers::SHIFT),
        Harness::key_event(Key::R, Modifiers::SHIFT),
        egui::Event::Text("R".into()),
    ]);
    h.frame(vec![egui::Event::ModifiersChanged(Modifiers::NONE)]);
    h.type_text("oom");
    assert!(h.ui.view_tools.modal.is_none(), "no modal scale");
    h.key(Key::Enter, Modifiers::NONE);
    h.idle();
    assert_eq!(h.core.active_world().name(alpha), "Room");
    assert_eq!(h.core.selection.len(), 1);
}

/// With the scene view maximized (no hierarchy), F2 opens a rename window
/// over the scene view.
#[test]
fn f2_in_a_maximized_scene_view_opens_a_rename_window() {
    let mut h = harness_with_entities();
    let alpha = h.core.selection.primary().unwrap();
    let centre = h.panel(&Tab::Scene).center();
    h.hover(centre);
    h.key(Key::Space, Modifiers::SHIFT);
    assert!(h.ui.maximized.is_some());
    h.hover(centre);
    h.key(Key::F2, Modifiers::NONE);
    h.idle();
    h.idle();
    assert!(h.ui.hierarchy.rename_popup, "rename window");
    assert!(h.find_containing("Enter renames").is_some());
    h.key(Key::A, Modifiers::COMMAND);
    h.type_text("Door");
    h.key(Key::Enter, Modifiers::NONE);
    h.idle();
    assert_eq!(h.core.active_world().name(alpha), "Door");
    assert!(h.ui.renaming.is_none() && !h.ui.hierarchy.rename_popup);
    assert_eq!(h.core.selection.len(), 1, "nothing else happened");
    // Escape cancels.
    h.hover(centre);
    h.key(Key::F2, Modifiers::NONE);
    h.idle();
    h.type_text("X");
    h.key(Key::Escape, Modifiers::NONE);
    h.idle();
    assert_eq!(h.core.active_world().name(alpha), "Door");
}

/// F2 while the inspector has the keyboard renames in its name field.
#[test]
fn f2_in_the_inspector_focuses_its_name_field() {
    let mut h = harness_with_entities();
    let alpha = h.core.selection.primary().unwrap();
    let spot = empty_spot(&h, &Tab::Inspector);
    h.click(spot);
    h.key(Key::F2, Modifiers::NONE);
    h.idle();
    assert!(h.ui.renaming.is_none(), "not the hierarchy");
    assert!(
        h.ctx.memory(|m| m.focused()).is_some(),
        "name field focused"
    );
    h.type_text("Lamp");
    h.key(Key::Enter, Modifiers::NONE);
    h.idle();
    assert_eq!(h.core.active_world().name(alpha), "Lamp");
}

/// The scale link: clicked on, typing one scale axis scales all three in
/// proportion; off, only that axis changes unless Ctrl is held.
#[test]
fn the_scale_link_scales_every_axis_in_proportion() {
    use ember_runtime::core::Transform;
    use ember_runtime::core::glam::Vec3;
    let mut h = harness_with_entities();
    let alpha = h.core.selection.primary().unwrap();
    h.core
        .edit("scale", |w, _| {
            let mut t = w.get::<Transform>(alpha).map(|t| *t).unwrap_or_default();
            t.scale = Vec3::new(1.0, 2.0, 4.0);
            w.insert(alpha, t)
                .map_err(|e| crate::core::EditorError::Invalid(e.to_string()))
        })
        .unwrap();
    h.idle();
    let inspector = h.panel(&Tab::Inspector);
    let scale = |h: &Harness| h.core.active_world().get::<Transform>(alpha).unwrap().scale;
    // The link icon (unlinked) sits in front of the scale fields.
    let link = h
        .find_in(super::icons::LINK_BREAK, inspector)
        .expect("the scale link toggle");
    h.click(link.center());
    h.idle();
    assert!(h.ui.prefs.scale_linked, "linked");
    assert!(h.find_in(super::icons::LINK, inspector).is_some());
    let row = h.find_in("Scale", inspector).expect("scale row");
    let x_field = Pos2::new(inspector.max.x - 150.0, row.center().y);
    h.click(x_field);
    h.idle();
    h.key(Key::A, Modifiers::COMMAND);
    h.type_text("3");
    h.key(Key::Enter, Modifiers::NONE);
    h.idle();
    assert!(
        scale(&h).abs_diff_eq(Vec3::new(3.0, 6.0, 12.0), 1e-4),
        "{}",
        scale(&h)
    );
    // The undo step says what changed.
    let name = h.core.active_world().name(alpha);
    assert_eq!(
        h.core.history.undo_label(),
        Some(format!("Set {name} › Transform › Scale").as_str())
    );
    // Unlinked: one axis only.
    h.click(h.find_in(super::icons::LINK, inspector).unwrap().center());
    h.idle();
    assert!(!h.ui.prefs.scale_linked);
    h.click(x_field);
    h.idle();
    h.key(Key::A, Modifiers::COMMAND);
    h.type_text("1");
    h.key(Key::Enter, Modifiers::NONE);
    h.idle();
    assert!(
        scale(&h).abs_diff_eq(Vec3::new(1.0, 6.0, 12.0), 1e-4),
        "{}",
        scale(&h)
    );
}

/// Review item (proportional scale lock): with the link on, the axis typed in
/// drives and the other two keep their ratio to it, and the status bar says
/// which axis drove; the scale edits of a linked row are not mistaken for X.
#[test]
fn a_linked_scale_edit_says_which_axis_drove() {
    use ember_runtime::core::Transform;
    use ember_runtime::core::glam::Vec3;
    let mut h = harness_with_entities();
    let alpha = h.core.selection.primary().unwrap();
    h.core
        .edit("scale", |w, _| {
            let mut t = w.get::<Transform>(alpha).map(|t| *t).unwrap_or_default();
            t.scale = Vec3::new(1.0, 2.0, 4.0);
            w.insert(alpha, t)
                .map_err(|e| crate::core::EditorError::Invalid(e.to_string()))
        })
        .unwrap();
    h.ui.prefs.scale_linked = true;
    h.idle();
    let inspector = h.panel(&Tab::Inspector);
    let row = h.find_in("Scale", inspector).expect("scale row");
    let y_field = h
        .texts()
        .iter()
        .find(|(t, r)| t.starts_with("2.0") && (r.center().y - row.center().y).abs() < 6.0)
        .map(|(_, r)| r.center())
        .unwrap_or_else(|| panic!("the Y scale field: {:?}", h.texts()));
    h.click(y_field);
    h.idle();
    h.key(Key::A, Modifiers::COMMAND);
    h.type_text("3");
    h.key(Key::Enter, Modifiers::NONE);
    h.idle();
    let scale = h.core.active_world().get::<Transform>(alpha).unwrap().scale;
    assert!(
        scale.abs_diff_eq(Vec3::new(1.5, 3.0, 6.0), 1e-4),
        "Y drives: {scale}"
    );
    let status =
        h.ui.status
            .as_ref()
            .map(|s| s.0.clone())
            .unwrap_or_default();
    assert!(
        status.contains("Y drove") && status.contains("X and Z scaled ×1.5"),
        "{status}"
    );
}

#[test]
fn long_problem_messages_wrap_inside_the_problems_strip() {
    // A 1366×768 laptop: the strip is narrow.
    let mut h = Harness::with_screen(egui::vec2(1366.0, 768.0));
    // `nothing_like_this` is unknown: a long "did you mean" error.
    let name = format!("nothing_like_this_name{}", "_anywhere".repeat(16));
    let long = format!("fn on_update(dt: float) {{\n    let _v: int = {name}\n}}\n");
    h.core
        .write_script("scripts/long.spk", &long, true)
        .unwrap();
    super::script_editor::open(&mut h.core, &mut h.ui, "scripts/long.spk");
    h.idle();
    h.idle();
    let panel = h.panel(&Tab::Script("scripts/long.spk".into()));
    let row = h
        .find_containing("nothing_like_this_name_anywhere")
        .into_iter()
        .chain(
            h.texts_containing("unknown")
                .iter()
                .filter_map(|t| h.find(t)),
        )
        .find(|r| r.min.y > panel.center().y)
        .expect("the problem row");
    assert!(
        row.max.x <= panel.max.x + 1.0,
        "the message stays inside the panel: {row:?} in {panel:?}"
    );
    assert!(row.height() > 20.0, "it wrapped onto more lines: {row:?}");
}

#[test]
fn an_open_script_is_checked_again_when_a_module_it_imports_changes() {
    let mut h = Harness::new();
    let combat = "enum Msg { Damage(int), Heal(int) }\n";
    let player = "import \"scripts/combat.spk\"\n\nfn on_message(m: combat.Msg) {\n    match m {\n        Damage(n) => { print(n) }\n        Heal(n) => { print(n) }\n    }\n}\n";
    h.core
        .write_script("scripts/combat.spk", combat, false)
        .unwrap();
    h.core
        .write_script("scripts/player.spk", player, false)
        .unwrap();
    super::script_editor::open(&mut h.core, &mut h.ui, "scripts/player.spk");
    h.idle();
    let errors = |h: &Harness| {
        h.ui.scripts["scripts/player.spk"]
            .diagnostics
            .iter()
            .filter(|d| d.is_error())
            .count()
    };
    assert_eq!(errors(&h), 0);
    // Saved elsewhere (another tab, RPC): the player tab knows at once.
    let stun = "enum Msg { Damage(int), Heal(int), Stun(float) }\n";
    h.core
        .write_script("scripts/combat.spk", stun, false)
        .unwrap();
    h.idle();
    assert_eq!(errors(&h), 1, "the new variant is not covered");
    // Saved by another program: the watcher's report does the same.
    std::fs::write(h.core.project_dir.join("scripts/combat.spk"), combat).unwrap();
    h.core.scripts_changed_on_disk();
    h.idle();
    assert_eq!(errors(&h), 0);
}

/// The bounding box of the script editor's text (the galley of `text`).
fn code_rect(h: &Harness, text: &str) -> egui::Rect {
    h.texts()
        .iter()
        .filter(|(t, _)| t == text)
        .map(|(_, r)| *r)
        .next()
        .unwrap_or_else(|| panic!("the script text is not drawn: {:?}", h.texts()))
}

#[test]
fn hovering_a_name_while_paused_shows_its_value() {
    let mut h = game_with_breakpoint();
    h.core.tick(1.0 / 60.0);
    assert!(h.core.is_debug_paused());
    for _ in 0..3 {
        h.idle();
    }
    // `count` on line 1 ("var count: int = 0"); the code is monospace.
    let code = code_rect(&h, COUNTER);
    let widest = COUNTER.lines().map(str::len).max().unwrap() as f32;
    let char_w = code.width() / widest;
    let at = Pos2::new(code.min.x + 6.5 * char_w, code.min.y + 5.0);
    h.hover(at);
    for _ in 0..40 {
        h.idle();
    }
    let tip: Vec<&str> = h
        .texts()
        .iter()
        .filter(|(_, r)| r.min.y > at.y)
        .map(|(t, _)| t.as_str())
        .collect();
    assert!(
        tip.windows(4).any(|w| w == ["count", "int", "=", "0"]),
        "value tooltip missing: {tip:?}"
    );
    assert!(
        h.find_containing("go to definition").is_none(),
        "the value replaces the symbol tooltip while paused"
    );
    // A watch over a name this line cannot see is quietly "not in scope";
    // a real mistake stays an error.
    h.core
        .set_watches(vec!["count".into(), "dt2".into(), "count.x".into()])
        .unwrap();
    h.ui.focus_tab(Tab::Debug);
    h.hover(Pos2::new(1.0, 1.0));
    h.idle();
    h.idle();
    assert_eq!(
        h.texts_containing("not in scope").len(),
        1,
        "{:?}",
        h.texts()
    );
    assert!(h.find_containing("count.x").is_some());
}

#[test]
fn the_gutter_menu_makes_conditional_breakpoints_and_logpoints() {
    let mut h = Harness::new();
    h.core
        .write_script("scripts/c.spk", COUNTER, false)
        .unwrap();
    super::script_editor::open_at(&mut h.core, &mut h.ui, "scripts/c.spk", None);
    for _ in 0..3 {
        h.idle();
    }
    let panel = h.panel(&Tab::Script("scripts/c.spk".into()));
    let line3 = h
        .find_in("3", panel)
        .expect("line number 3 in the gutter")
        .center();
    let menu_below = |h: &Harness, label: &str| {
        h.find_containing(label)
            .unwrap_or_else(|| panic!("no `{label}` in {:?}", h.texts()))
            .center()
    };
    // Right-click the line number: add a conditional breakpoint.
    h.click_with(line3, PointerButton::Secondary);
    h.idle();
    let item = menu_below(&h, "Add Conditional Breakpoint");
    h.click(item);
    h.idle();
    assert!(
        matches!(h.ui.dialog, Some(super::state::Dialog::Breakpoint(_))),
        "{:?}",
        h.ui.dialog
    );
    h.type_text("count == 2");
    h.idle();
    let ok = h.find("OK").expect("OK button").center();
    h.click(ok);
    h.idle();
    assert!(h.ui.dialog.is_none());
    let rule = h.core.breakpoint_rule("scripts/c.spk", 3).cloned();
    assert_eq!(
        rule.and_then(|r| r.condition).as_deref(),
        Some("count == 2")
    );
    assert!(h.core.breakpoints_in("scripts/c.spk").contains(&3));
    // The same menu now edits it, and can make it a logpoint.
    h.click_with(line3, PointerButton::Secondary);
    h.idle();
    assert!(h.find_containing("Edit Breakpoint").is_some());
    let item = menu_below(&h, "Add Logpoint");
    h.click(item);
    h.idle();
    let message = h
        .find_containing("hit by {other.name}")
        .expect("the message field of a logpoint")
        .center();
    h.click(message);
    h.type_text("count is {count}");
    h.idle();
    let ok = h.find("OK").expect("OK button").center();
    h.click(ok);
    h.idle();
    let rule = h.core.breakpoint_rule("scripts/c.spk", 3).cloned().unwrap();
    assert_eq!(rule.condition.as_deref(), Some("count == 2"));
    assert_eq!(rule.log.as_deref(), Some("count is {count}"));
    // The Breakpoints list describes it.
    h.ui.focus_tab(Tab::Debug);
    h.idle();
    h.idle();
    assert!(
        h.find_containing("when count == 2 · logs \"count is {count}\"")
            .is_some(),
        "{:?}",
        h.texts()
    );
}

#[test]
fn play_from_here_by_its_shortcut_hands_the_keys_to_the_game_at_once() {
    let mut h = Harness::new();
    h.core.set_audio_enabled(false);
    let centre = h.ui.viewport_rect.center();
    h.hover(centre);
    h.key(Key::F5, Modifiers::COMMAND | Modifiers::SHIFT);
    h.idle();
    assert!(h.core.is_playing());
    assert!(h.ui.game_input, "no click into the view needed");
    // The next key is the game's, not the editor's Move tool.
    let mode = h.ui.gizmo_mode;
    h.burst(held(Key::W, "w", false));
    assert!(game_key_down(&h), "W reached the game");
    assert_eq!(h.ui.gizmo_mode, mode);
    h.burst(vec![key_up(Key::W)]);
}

/// Where the running game draws entity `name` (its centre), in egui points.
fn game_widget_centre(h: &Harness, name: &str) -> Option<Pos2> {
    let play = h.core.play.as_ref()?;
    let state = &play.sim.state;
    let e = state.world.find_by_name(name)?;
    let layout = state.ui_system.layout()?;
    let c = layout.screen_rect(layout.index_of(e)?).center();
    let to_points = h.ui.game_scale.max(0.25) / h.ctx.pixels_per_point();
    let min = h.ui.viewport_rect.min;
    Some(Pos2::new(min.x + c.x * to_points, min.y + c.y * to_points))
}

#[test]
fn play_hands_the_game_the_input_and_one_click_presses_its_buttons() {
    use crate::core::gameplay_presets::GameplayPreset;
    use ember_runtime::core::glam::Vec3;
    let mut h = Harness::new();
    h.core.set_audio_enabled(false);
    h.core
        .create_gameplay(GameplayPreset::GameRules, Vec3::ZERO, None)
        .unwrap();
    h.core
        .create_gameplay(GameplayPreset::TitleScreen, Vec3::ZERO, None)
        .unwrap();
    h.idle();
    // Play (the command behind the button, F5 and the menu): the game has
    // the keyboard and mouse at once.
    super::commands::start_play(&mut h.core, &mut h.ui);
    assert!(h.ui.game_input, "no click into the view needed");
    assert!(status(&h).contains("Shift+Esc"), "{}", status(&h));
    h.idle();
    h.idle();
    assert!(h.ui.game_input, "the Play click was not a click elsewhere");
    // Give the input back, then click the title screen's Play button: that
    // one click both hands the input over and presses the button.
    h.key(Key::Escape, Modifiers::SHIFT);
    h.idle();
    assert!(!h.ui.game_input);
    // The harness does not run the game by itself: a few frames lay its
    // menu out.
    for _ in 0..3 {
        h.core.tick(1.0 / 60.0);
    }
    let menu_shown = |h: &Harness| {
        let w = &h.core.play.as_ref().unwrap().sim.state.world;
        let menu = w.find_by_name("Menu").unwrap();
        w.get::<ember_runtime::core::ui::UiRect>(menu)
            .unwrap()
            .visible
    };
    assert!(menu_shown(&h));
    let button = game_widget_centre(&h, "Play Button").expect("the menu is laid out");
    h.hover(button);
    h.press_at(button, PointerButton::Primary);
    assert!(h.ui.game_input, "the press handed the input over");
    h.core.tick(1.0 / 60.0);
    h.release_at(button, PointerButton::Primary);
    h.core.tick(1.0 / 60.0);
    h.core.tick(1.0 / 60.0);
    assert!(h.ui.game_input);
    assert!(!menu_shown(&h), "and pressed Play: the menu closed");
}

fn play_paused(h: &Harness) -> bool {
    h.core.play.as_ref().is_some_and(|p| p.paused)
}

/// Plays with the game holding the keyboard (a click into the Scene view).
fn playing_with_the_keyboard(preset: super::keymap::KeymapPreset) -> Harness {
    let mut h = Harness::new();
    h.ui.prefs.keymap.switch_preset(preset);
    h.core.create_entity("Thing", None, None).unwrap();
    h.idle();
    h.core.start_play().unwrap();
    h.idle();
    let centre = h.panel(&Tab::Scene).center();
    h.click(centre);
    assert!(h.ui.game_input, "{preset:?}: the game has the keyboard");
    h
}

#[test]
fn every_presets_stop_and_pause_keys_work_while_the_game_has_the_keyboard() {
    use super::keymap::{KeymapPreset, is_game_key};
    for preset in KeymapPreset::ALL {
        let map = super::keymap::Keymap::new(&{
            let mut p = super::keymap::KeymapPrefs::default();
            p.switch_preset(preset);
            p
        });
        // Pause, then resume, with each of its keys.
        for s in map.bindings(Command::Pause).to_vec() {
            assert!(!is_game_key(&s), "{preset:?}: Pause on a game key");
            let mut h = playing_with_the_keyboard(preset);
            h.key(s.logical_key, s.modifiers);
            assert!(play_paused(&h), "{preset:?}: {s:?} paused");
            assert!(h.ui.game_input, "{preset:?}: the game keeps the keyboard");
            h.key(s.logical_key, s.modifiers);
            assert!(!play_paused(&h), "{preset:?}: {s:?} resumed");
        }
        // Stop with each of its keys, Play/Stop with its chords.
        assert!(!map.bindings(Command::Stop).is_empty(), "{preset:?}");
        for cmd in [Command::Stop, Command::PlayToggle] {
            for s in map.bindings(cmd).to_vec() {
                let mut h = playing_with_the_keyboard(preset);
                h.key(s.logical_key, s.modifiers);
                let stops = cmd == Command::Stop || !s.modifiers.is_none();
                assert_eq!(
                    !h.core.is_playing(),
                    stops,
                    "{preset:?}: {} on {s:?}",
                    cmd.label()
                );
            }
        }
    }
    // A plain F5 stays the game's (games quick-save with it).
    let mut h = playing_with_the_keyboard(KeymapPreset::Ember);
    h.key(Key::F5, Modifiers::NONE);
    assert!(h.core.is_playing(), "F5 reached the game");
    // Godot's F8 in particular (the user test).
    let mut h = playing_with_the_keyboard(KeymapPreset::Godot);
    h.key(Key::F8, Modifiers::NONE);
    assert!(!h.core.is_playing(), "F8 stops in the Godot preset");
}

#[test]
fn letter_keys_stay_the_games_even_when_bound_to_stop() {
    let mut h = playing_with_the_keyboard(super::keymap::KeymapPreset::Ember);
    h.ui.prefs
        .keymap
        .set(Command::Stop, &[parse_binding("Q").unwrap()]);
    h.idle();
    h.key(Key::Q, Modifiers::NONE);
    assert!(
        h.core.is_playing(),
        "Q is the game's while it has the keyboard"
    );
}

#[test]
fn a_hierarchy_click_never_lands_on_a_row_that_moved_under_the_pointer() {
    let mut h = Harness::new();
    let ids: Vec<_> = (0..20)
        .map(|i| {
            h.core
                .create_entity(&format!("Row {i:02}"), None, None)
                .unwrap()
        })
        .collect();
    h.core.selection.set(Some(ids[19]));
    h.idle();
    h.idle();
    let list = h.panel(&Tab::Hierarchy);
    let row = h.find_in("Row 10", list).expect("row drawn");
    // Press on Row 10; before the release the list moves up a row (an
    // entity above it goes away: a script, an undo, a collapse), so Row 11
    // is now under the pointer.
    h.press_at(row.center(), PointerButton::Primary);
    h.core.delete_entities(&[ids[0]]).unwrap();
    h.idle();
    h.idle();
    let under = h.find_in("Row 11", list).expect("row drawn");
    assert!(under.contains(Pos2::new(under.center().x, row.center().y)));
    h.release_at(row.center(), PointerButton::Primary);
    h.idle();
    assert_ne!(
        h.core.selection.primary(),
        Some(ids[11]),
        "the release over a row that moved there does not select it"
    );
    // A real click selects what it is on, and Ctrl+D duplicates that.
    h.click(h.find_in("Row 05", list).unwrap().center());
    assert_eq!(h.core.selection.ids(), &[ids[5]]);
    let before = entity_count(&h);
    h.key(Key::D, Modifiers::COMMAND);
    assert_eq!(entity_count(&h), before + 1);
    let dup = h.core.selection.primary().unwrap();
    assert_ne!(dup, ids[5]);
    assert!(h.core.active_world().name(dup).starts_with("Row 05"));
}

/// Shift+H over the scene isolates the selection (a chip says so and leaves it), and
/// Shift+H again shows the whole scene; the scene itself never changes.
#[test]
fn shift_h_isolates_the_selection_and_the_chip_leaves_it() {
    let mut h = harness_with_entities();
    let first = h.core.selection.primary().unwrap();
    h.core.dirty = false;
    let centre = h.panel(&Tab::Scene).center();
    h.hover(centre);
    h.key(Key::H, Modifiers::SHIFT);
    h.idle();
    let view = h.core.local_view().expect("local view on");
    assert_eq!(
        view.roots().iter().copied().collect::<Vec<_>>(),
        vec![first]
    );
    assert!(!h.core.dirty, "view state only");
    assert!(
        h.find_containing("Local view: 1 object").is_some(),
        "{:?}",
        h.texts_containing("Local view")
    );
    h.key(Key::H, Modifiers::SHIFT);
    h.idle();
    assert!(h.core.local_view().is_none(), "Shift+H again leaves");
    assert!(h.find_containing("Local view:").is_none());

    h.key(Key::H, Modifiers::SHIFT);
    h.idle();
    let exit = h.find("Exit").expect("the chip's Exit button");
    h.click(exit.center());
    h.idle();
    assert!(h.core.local_view().is_none(), "Exit leaves");
}

/// Lena typed in the Hierarchy's search box, clicked a row, pressed
/// Ctrl+A and Backspace to clear the text, and 50 objects were deleted.
/// Backspace right after a text field (or while the Hierarchy is
/// filtered) never deletes; deleting every top-level object asks first.
#[test]
fn backspace_after_the_search_box_never_deletes_and_mass_deletes_ask_first() {
    let mut h = harness_with_entities();
    let before = entity_count(&h);
    let hierarchy = h.panel(&Tab::Hierarchy);
    let search = h.find_in("Search", hierarchy).expect("the search box");
    h.click(search.center());
    h.type_text("a");
    h.idle();
    let alpha = h.find_in("Alpha", hierarchy).expect("the Alpha row");
    h.click(alpha.center());
    h.idle();
    assert!(h.ctx.memory(|m| m.focused()).is_none(), "the box let go");
    h.key(Key::A, Modifiers::COMMAND);
    h.key(Key::Backspace, Modifiers::NONE);
    assert_eq!(entity_count(&h), before, "Backspace deleted objects");
    assert!(status(&h).contains("Backspace"), "{}", status(&h));
    // With the search cleared and the field long left, Backspace deletes
    // again (Unity's habit on macOS), one object without asking.
    h.ui.hierarchy.filter.clear();
    h.ui.text_focus_at = None;
    h.idle();
    let alpha = h.find_in("Alpha", hierarchy).expect("the Alpha row");
    h.click(alpha.center());
    h.ui.text_focus_at = None;
    h.key(Key::Backspace, Modifiers::NONE);
    assert_eq!(entity_count(&h), before - 1, "{}", status(&h));
    h.core.undo().unwrap();
    h.idle();

    // Select All + Delete: every top-level object goes only after a yes.
    let beta = h.find_in("Beta", hierarchy).expect("the Beta row");
    h.click(beta.center());
    h.key(Key::A, Modifiers::COMMAND);
    let all = h.core.selection.len();
    assert!(all >= 3);
    h.key(Key::Delete, Modifiers::NONE);
    assert!(matches!(
        h.ui.dialog,
        Some(super::state::Dialog::DeleteObjects { .. })
    ));
    h.idle();
    assert!(
        h.find_containing(&format!("Delete {all} objects"))
            .is_some(),
        "{:?}",
        h.texts_containing("Delete")
    );
    h.key(Key::Escape, Modifiers::NONE);
    h.idle();
    assert!(h.ui.dialog.is_none());
    assert_eq!(entity_count(&h), before, "cancel keeps everything");
    h.key(Key::Delete, Modifiers::NONE);
    h.idle();
    let button = h
        .texts()
        .iter()
        .filter(|(t, _)| t == "Delete")
        .map(|(_, r)| *r)
        .max_by(|a, b| a.min.y.total_cmp(&b.min.y))
        .expect("the dialog's Delete button");
    h.click(button.center());
    h.idle();
    assert!(entity_count(&h) <= before - all, "{}", status(&h));
    h.core.undo().unwrap();
    assert_eq!(entity_count(&h), before, "one undo brings them back");
}

#[test]
fn deleting_many_objects_asks_first() {
    use super::commands::{CONFIRM_DELETE_OVER, needs_delete_confirmation};
    use ember_runtime::core::EntityId;
    let mut w = ember_runtime::core::World::new();
    let ids: Vec<EntityId> = (0..CONFIRM_DELETE_OVER + 3)
        .map(|i| w.spawn_named(format!("E{i}")))
        .collect();
    assert!(!needs_delete_confirmation(&w, &ids[..1]));
    assert!(!needs_delete_confirmation(&w, &ids[..CONFIRM_DELETE_OVER]));
    assert!(needs_delete_confirmation(
        &w,
        &ids[..CONFIRM_DELETE_OVER + 1]
    ));
    assert!(needs_delete_confirmation(&w, &ids));
    // Every top-level object of a small scene.
    let mut small = ember_runtime::core::World::new();
    let few: Vec<EntityId> = (0..3).map(|i| small.spawn_named(format!("S{i}"))).collect();
    assert!(needs_delete_confirmation(&small, &few));
    assert!(!needs_delete_confirmation(&small, &few[..2]));
}

/// Opens the menu bar's Create menu and returns the rectangle of `item`.
fn create_menu_item(h: &mut Harness, item: &str) -> egui::Rect {
    let bar = h
        .texts()
        .iter()
        .filter(|(t, _)| t == "Create")
        .map(|(_, r)| *r)
        .min_by(|a, b| a.min.y.total_cmp(&b.min.y))
        .expect("the Create menu");
    h.click(bar.center());
    h.idle();
    h.find_containing(item)
        .unwrap_or_else(|| panic!("no {item:?} in the Create menu"))
}

/// Create → Empty starts an inline rename (Unity), like Create → Folder:
/// the letters typed are the name, never the W/E/R tools.
#[test]
fn create_empty_starts_an_inline_rename() {
    let mut h = harness_with_entities();
    h.core.selection.clear();
    h.idle();
    let mode = h.ui.gizmo_mode;
    let empty = create_menu_item(&mut h, "Empty");
    h.click(empty.center());
    h.idle();
    let id = h
        .core
        .selection
        .primary()
        .expect("the new empty is selected");
    assert!(h.ui.renaming.is_some(), "a rename started");
    h.type_text("Spawner");
    h.key(Key::Enter, Modifiers::NONE);
    h.idle();
    assert_eq!(h.core.active_world().name(id), "Spawner");
    assert_eq!(h.ui.gizmo_mode, mode, "letters did not reach the tools");
}

/// The Create menu's entries keep their places whether or not something
/// is selected: Empty Child is disabled, not inserted (Lena).
#[test]
fn create_menu_entries_keep_their_places_with_a_selection() {
    let mut h = harness_with_entities();
    h.core.selection.clear();
    h.idle();
    let lights = create_menu_item(&mut h, "Lights");
    assert!(
        h.find_containing("Empty Child").is_some(),
        "listed, disabled"
    );
    h.key(Key::Escape, Modifiers::NONE);
    h.idle();
    let first = h.core.active_world().entities()[0];
    h.core.selection.set(Some(first));
    h.idle();
    let lights2 = create_menu_item(&mut h, "Lights");
    assert!(
        (lights.min.y - lights2.min.y).abs() < 0.5,
        "{lights:?} vs {lights2:?}"
    );
}

/// Priya could not deselect in a scene with a big floor (a click on the
/// ground selects the ground, as in Unity). Esc in the Scene view
/// deselects, the status bar says so, and its "1 selected" is clickable.
#[test]
fn esc_and_the_status_bar_deselect() {
    let mut h = harness_with_entities();
    assert_eq!(h.core.selection.len(), 1);
    h.idle();
    let hint = super::layout::status_hint(&h.ctx, &h.core, &h.ui);
    assert!(hint.contains("Escape: deselect"), "{hint}");
    let centre = h.ui.viewport_rect.center();
    h.hover(centre);
    h.key(Key::Escape, Modifiers::NONE);
    assert!(h.core.selection.is_empty(), "Esc deselected");
    let first = h.core.active_world().entities()[0];
    h.core.selection.set(Some(first));
    h.ui.status = None;
    h.idle();
    let count = h.find("1 selected").expect("the selection count");
    h.click(count.center());
    h.idle();
    assert!(h.core.selection.is_empty(), "the count deselects");
}

#[test]
fn the_status_bar_counts_objects_and_parts() {
    use crate::core::viewport::object_and_part_counts;
    let mut h = harness_with_entities();
    let (objects, parts) = object_and_part_counts(h.core.active_world());
    // A gameplay piece is one object however many entities it has.
    let goal = super::commands::create_preset_at(&mut h.core, &mut h.ui, "Goal", None, None)
        .expect("a goal");
    let world = h.core.active_world();
    assert!(!world.children(goal).is_empty(), "the goal has parts");
    let (o2, p2) = object_and_part_counts(world);
    assert_eq!(o2, objects + 1);
    assert_eq!(p2, parts + world.descendants(goal).len());
    assert_eq!(o2 + p2, world.len());
    // A Ctrl+G group holds the user's own objects.
    let ids: Vec<_> = world
        .entities()
        .into_iter()
        .filter(|e| ["Alpha", "Beta"].contains(&world.name(*e).as_str()))
        .collect();
    h.core.group_entities_on_grid(&ids, "Group", 0.0).unwrap();
    let (o3, p3) = object_and_part_counts(h.core.active_world());
    assert_eq!((o3, p3), (o2 + 1, p2));
    assert_eq!(super::layout::count_text(1, 0), "1 object");
    assert_eq!(super::layout::count_text(88, 41), "88 objects · 41 parts");
}

/// Maya's game view sizes: a 4:3 game in a wide scene view is letterboxed,
/// the game sees the image's size, and the mouse maps into it; a fixed
/// 1920×1080 is what the game sees even shown smaller.
#[test]
fn the_game_view_letterboxes_to_its_size_and_the_game_sees_it() {
    use crate::core::game_resolution::GameResolution;
    let mut h = Harness::new();
    h.idle();
    let area = h.ui.viewport_rect;
    super::viewport::set_game_size(
        &mut h.core,
        &mut h.ui,
        GameResolution::Aspect { w: 4, h: 3 },
    );
    h.idle();
    h.core.start_play().unwrap();
    h.idle();
    h.idle();
    let view = h.ui.viewport_rect;
    assert!(
        (view.width() / view.height() - 4.0 / 3.0).abs() < 0.01,
        "{view:?} is 4:3"
    );
    assert!(view.width() < area.width(), "bars at the sides of {area:?}");
    assert!((view.center().x - area.center().x).abs() < 1.0, "centred");
    let screen = h.core.play.as_ref().unwrap().sim.state.screen_size;
    assert!(
        (screen.x / screen.y - 4.0 / 3.0).abs() < 0.01,
        "the game sees 4:3 from on_start: {screen:?}"
    );
    // The size menu is in the game view's own strip.
    assert!(h.find_containing("4:3").is_some());
    // A click in the middle of the image is the middle of the game.
    let centre = view.center();
    h.hover(centre);
    h.press_at(centre, PointerButton::Primary);
    h.release_at(centre, PointerButton::Primary);
    h.hover(centre);
    let play = h.core.play.as_ref().unwrap();
    let pos = play.sim.state.input.mouse_position();
    let screen = play.sim.state.screen_size;
    assert!(
        (pos.x - screen.x * 0.5).abs() < 2.0 && (pos.y - screen.y * 0.5).abs() < 2.0,
        "{pos:?} in {screen:?}"
    );
    h.core.stop_play();

    // A fixed resolution: shown scaled to fit, the game sees all of it.
    super::viewport::set_game_size(
        &mut h.core,
        &mut h.ui,
        GameResolution::Fixed { w: 1920, h: 1080 },
    );
    h.idle();
    h.core.start_play().unwrap();
    h.idle();
    h.idle();
    let play = h.core.play.as_ref().unwrap();
    assert_eq!(play.sim.state.screen_size, glam::Vec2::new(1920.0, 1080.0));
    let view = h.ui.viewport_rect;
    assert!(
        (view.width() / view.height() - 16.0 / 9.0).abs() < 0.01,
        "{view:?}"
    );
    h.core.stop_play();
    // Free again: the whole view.
    super::viewport::set_game_size(&mut h.core, &mut h.ui, GameResolution::Free);
    h.idle();
    assert_eq!(h.ui.viewport_rect, area);
}

#[test]
fn the_game_pauses_in_the_background_only_when_asked() {
    use super::commands::window_focus_changed;
    let mut h = Harness::new();
    h.core.create_entity("Thing", None, None).unwrap();
    h.core.start_play().unwrap();
    h.idle();
    // Off by default, like Unity: the game keeps running.
    assert!(!h.ui.prefs.pause_on_focus_loss);
    window_focus_changed(&mut h.core, &mut h.ui, false);
    assert!(!play_paused(&h));
    window_focus_changed(&mut h.core, &mut h.ui, true);

    // Switched on from the Play menu's command: pauses, says why, resumes.
    let ctx = h.ctx.clone();
    super::commands::run(
        Command::TogglePauseOnFocusLoss,
        &ctx,
        &mut h.core,
        &mut h.ui,
    );
    assert!(h.ui.prefs.pause_on_focus_loss);
    window_focus_changed(&mut h.core, &mut h.ui, false);
    assert!(play_paused(&h));
    h.idle();
    assert!(
        h.find_containing("paused while the editor is in the background")
            .is_some(),
        "the status bar says why: {:?}",
        h.texts_containing("paused")
    );
    window_focus_changed(&mut h.core, &mut h.ui, true);
    assert!(!play_paused(&h), "back in front: the game runs again");

    // A game the user paused stays paused when the window returns.
    h.core.set_paused(true).unwrap();
    window_focus_changed(&mut h.core, &mut h.ui, false);
    window_focus_changed(&mut h.core, &mut h.ui, true);
    assert!(play_paused(&h));
    // Pausing again by hand in the background is the user's choice too:
    // coming back does not resume it.
    h.core.set_paused(false).unwrap();
    window_focus_changed(&mut h.core, &mut h.ui, false);
    super::commands::run(Command::Pause, &ctx, &mut h.core, &mut h.ui);
    assert!(!play_paused(&h));
    super::commands::run(Command::Pause, &ctx, &mut h.core, &mut h.ui);
    window_focus_changed(&mut h.core, &mut h.ui, true);
    assert!(play_paused(&h));
}

#[test]
fn undoing_past_the_save_says_so() {
    let mut h = Harness::new();
    h.core.create_entity("Wall", None, None).unwrap();
    h.core.save_scene(Some("scenes/saved.scene.ron")).unwrap();
    h.core.create_entity("Ramp", None, None).unwrap();
    let ctx = h.ctx.clone();
    let status = |h: &Harness| {
        h.ui.status
            .as_ref()
            .map(|s| s.0.clone())
            .unwrap_or_default()
    };
    super::commands::run(Command::Undo, &ctx, &mut h.core, &mut h.ui);
    assert_eq!(status(&h), "Undid Create Ramp: back to the saved scene");
    assert!(h.ui.toasts.is_empty());
    super::commands::run(Command::Undo, &ctx, &mut h.core, &mut h.ui);
    assert!(
        status(&h).starts_with("Undid Create Wall: past the last save"),
        "{}",
        status(&h)
    );
    assert_eq!(h.ui.toasts.len(), 1, "a warning toast too");
    // The Undo History marks where the save is: one redo away.
    assert_eq!(h.core.history_steps().saved, Some(1));
    super::commands::run(Command::Redo, &ctx, &mut h.core, &mut h.ui);
    assert_eq!(status(&h), "Redid Create Wall: back to the saved scene");
    super::commands::run(Command::Redo, &ctx, &mut h.core, &mut h.ui);
    assert!(
        status(&h).contains("(Undo goes back to it)"),
        "{}",
        status(&h)
    );
}
