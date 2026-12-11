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
    if h.find("Normals").is_none() {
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
fn the_first_click_on_the_game_view_reaches_the_game() {
    let mut h = Harness::new();
    h.core.start_play().unwrap();
    h.idle();
    assert!(!h.ui.game_input);
    let centre = h.panel(&Tab::Scene).center();
    h.hover(centre);
    h.press_at(centre, PointerButton::Primary);
    assert!(h.ui.game_input, "the press captured input");
    let input = &h.core.play.as_ref().unwrap().sim.state.input;
    assert!(
        input.mouse_pressed(MouseButton::Left),
        "the game saw the press"
    );
    h.release_at(centre, PointerButton::Primary);
    let input = &h.core.play.as_ref().unwrap().sim.state.input;
    assert!(!input.mouse_down(MouseButton::Left), "and the release");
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
fn enter_completes_a_typed_prefix() {
    let mut h = script_at_end("var n: int = 0\n");
    type_chars(&mut h, "ret");
    assert!(
        h.ui.scripts["scripts/e.spk"].completion.is_some(),
        "list shown"
    );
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
    // `ret` + `u` and Enter: still a prefix, so Enter completes.
    let mut h = script_at_end("var n: int = 0\n");
    type_chars(&mut h, "ret");
    h.burst(vec![
        egui::Event::Text("u".into()),
        Harness::key_event(Key::Enter, Modifiers::NONE),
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
    assert_eq!(pending.others, vec![Command::DebugToggleBreakpoint]);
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
    // Releasing W ends the swallowing: the next key types normally.
    h.burst(vec![key_up(Key::W)]);
    h.burst(held(Key::X, "x", false));
    let text = &h.ui.scripts["scripts/c.spk"].text;
    assert_eq!(
        text.replacen('x', "", 1),
        COUNTER,
        "typing works again after the release: {text}"
    );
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
