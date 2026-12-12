//! Plays the sandbox's retained-UI demo (`scenes/ui_demo.scene.ron`) headless: a main menu
//! with Start/Options/Quit buttons, a volume slider, a name field and a toggle, a pause menu
//! and a HUD. It is driven with simulated pointer and keyboard input, and the menu script's
//! exports prove the `on_ui_*` hooks fired; a second pass uses the keyboard only.

use std::path::PathBuf;
use std::sync::Arc;

use ember_runtime::audio::Audio;
use ember_runtime::core::assets::{AssetSource, FsAssetSource};
use ember_runtime::core::glam::Vec2;
use ember_runtime::core::input::{Key, MouseButton};
use ember_runtime::core::project::ProjectManifest;
use ember_runtime::core::scene::{SceneFile, SceneSettings};
use ember_runtime::core::ui::{UiCanvas, UiImage, UiRect, UiScaleMode, UiScrollView};
use ember_runtime::core::{EntityId, World};
use ember_runtime::hud::UiCommand;
use ember_runtime::spark::Value;
use ember_runtime::{LogLevel, Simulation};

const DT: f64 = 1.0 / 60.0;

fn sandbox() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../projects/sandbox")
}

fn demo() -> Simulation {
    let dir = sandbox();
    let manifest = ProjectManifest::load(&dir).unwrap();
    let assets: Arc<dyn AssetSource> = Arc::new(FsAssetSource::new(&dir));
    let mut sim = Simulation::from_scene_path(
        "scenes/ui_demo.scene.ron",
        assets,
        Audio::silent(),
        &manifest.simulation,
    )
    .unwrap();
    sim.state.screen_size = Vec2::new(1280.0, 720.0);
    sim.start();
    sim.step_frames(2, DT);
    sim
}

fn id(sim: &Simulation, name: &str) -> EntityId {
    sim.state
        .world
        .find_by_name(name)
        .unwrap_or_else(|| panic!("no entity named {name}"))
}

fn menu(sim: &Simulation) -> EntityId {
    id(sim, "Menu Canvas")
}

fn export(sim: &Simulation, name: &str) -> Value {
    sim.state
        .script_export(menu(sim), name)
        .unwrap_or_else(|| panic!("no export {name}"))
}

fn int(sim: &Simulation, name: &str) -> i64 {
    export(sim, name).as_int().unwrap()
}

fn flag(sim: &Simulation, name: &str) -> bool {
    export(sim, name).as_bool().unwrap()
}

fn float(sim: &Simulation, name: &str) -> f64 {
    export(sim, name).as_float().unwrap()
}

fn text(sim: &Simulation, name: &str) -> String {
    export(sim, name).as_str().unwrap().to_string()
}

/// Screen rect (min, size) of a laid-out element.
fn rect(sim: &Simulation, name: &str) -> (Vec2, Vec2) {
    let l = sim.state.ui_system.layout().expect("laid out");
    let i = l
        .index_of(id(sim, name))
        .unwrap_or_else(|| panic!("{name} is not visible"));
    let r = l.screen_rect(i);
    (r.min, r.size())
}

fn center(sim: &Simulation, name: &str) -> Vec2 {
    let (min, size) = rect(sim, name);
    min + size * 0.5
}

fn visible(sim: &Simulation, name: &str) -> bool {
    sim.state
        .ui_system
        .layout()
        .and_then(|l| l.node(id(sim, name)))
        .is_some()
}

fn move_to(sim: &mut Simulation, p: Vec2) {
    sim.state.input.set_mouse_position(p);
    sim.step_frames(1, DT);
}

fn click(sim: &mut Simulation, p: Vec2) {
    move_to(sim, p);
    sim.state.input.press_mouse(MouseButton::Left);
    sim.step_frames(1, DT);
    sim.state.input.release_mouse(MouseButton::Left);
    sim.step_frames(1, DT);
}

fn tap(sim: &mut Simulation, key: Key) {
    sim.state.input.press_key(key);
    sim.step_frames(1, DT);
    sim.state.input.release_key(key);
    sim.step_frames(1, DT);
}

fn typed(sim: &mut Simulation, s: &str) {
    sim.state.input.push_text(s);
    sim.step_frames(1, DT);
}

fn focused(sim: &Simulation) -> Option<String> {
    sim.state
        .ui_system
        .focused()
        .map(|e| sim.state.world.name(e))
}

fn assert_no_errors(sim: &Simulation) {
    let errors: Vec<String> = sim
        .state
        .log
        .entries()
        .filter(|e| e.level == LogLevel::Error || e.source == "ui")
        .map(|e| format!("[{}] {}", e.source, e.message))
        .collect();
    assert!(errors.is_empty(), "{}", errors.join("\n"));
}

#[test]
fn main_menu_with_the_pointer() {
    let mut sim = demo();
    assert_no_errors(&sim);
    // The menu script focused Start for keyboard players.
    assert_eq!(focused(&sim).as_deref(), Some("Start Button"));
    assert!(int(&sim, "focus_gained") >= 1);
    assert!(visible(&sim, "Main Menu") && !visible(&sim, "HUD"));
    // The UI was drawn: retained text boxes and textured meshes reach the HUD commands.
    assert!(
        sim.state
            .ui
            .iter()
            .any(|c| matches!(c, UiCommand::TextBox(t) if t.style.text() == "Start"))
    );
    assert!(
        sim.state
            .ui
            .iter()
            .any(|c| matches!(c, UiCommand::Mesh(m) if m.texture.is_some()))
    );

    // A host can tell a click on a widget from a click on the game (the editor's play
    // view passes the click that takes the mouse on to the UI).
    let start = center(&sim, "Start Button");
    assert!(sim.state.ui_system.takes_click_at(&sim.state.world, start));
    assert!(
        !sim.state
            .ui_system
            .takes_click_at(&sim.state.world, Vec2::new(2.0, 2.0))
    );
    assert!(
        !sim.state
            .ui_system
            .takes_click_at(&sim.state.world, Vec2::NAN)
    );

    // Hover and click Options: the hooks run, and the click never reaches the game.
    hover_on(&mut sim, "Options Button");
    assert!(int(&sim, "hovers") >= 1);
    assert!(flag(&sim, "over_ui"));
    assert!(sim.state.ui_system.pointer_over_ui());
    assert!(!visible(&sim, "Credits"));
    click_on(&mut sim, "Options Button");
    assert_eq!(int(&sim, "options_clicks"), 1);
    assert!(visible(&sim, "Credits"), "options toggled the credits");
    assert_eq!(int(&sim, "game_clicks"), 0, "UI captured the click");
    assert_eq!(focused(&sim).as_deref(), Some("Options Button"));

    // Drag the volume slider to a quarter: values snap to the 0.05 step.
    let (area_min, area_size) = rect(&sim, "Handle Area");
    let y = area_min.y + area_size.y * 0.5;
    move_to(&mut sim, Vec2::new(area_min.x + area_size.x * 0.9, y));
    sim.state.input.press_mouse(MouseButton::Left);
    sim.step_frames(1, DT);
    assert!(
        (float(&sim, "volume") - 0.9).abs() < 1e-6,
        "{}",
        float(&sim, "volume")
    );
    sim.state
        .input
        .set_mouse_position(Vec2::new(area_min.x + area_size.x * 0.26, y));
    sim.step_frames(1, DT);
    // Leaving the slider while dragging keeps dragging (clamped).
    sim.state
        .input
        .set_mouse_position(Vec2::new(area_min.x - 500.0, y + 300.0));
    sim.step_frames(1, DT);
    assert_eq!(float(&sim, "volume"), 0.0);
    sim.state
        .input
        .set_mouse_position(Vec2::new(area_min.x + area_size.x * 0.26, y));
    sim.step_frames(1, DT);
    sim.state.input.release_mouse(MouseButton::Left);
    sim.step_frames(1, DT);
    assert!(
        (float(&sim, "volume") - 0.25).abs() < 1e-6,
        "{}",
        float(&sim, "volume")
    );
    assert_eq!(int(&sim, "game_clicks"), 0);
    // The handle followed the value.
    let handle = center(&sim, "Handle").x;
    assert!(
        (handle - (area_min.x + area_size.x * 0.25)).abs() < 1.5,
        "{handle}"
    );

    // Type a name: click the field, type, fix a typo, submit with Enter.
    click_on(&mut sim, "Name Field");
    assert_eq!(focused(&sim).as_deref(), Some("Name Field"));
    assert!(sim.state.ui_system.keyboard_captured());
    typed(&mut sim, "Adx");
    tap(&mut sim, Key::Backspace);
    typed(&mut sim, "a ✓");
    assert_eq!(text(&sim, "player_name"), "Ada ✓");
    // Arrows move the caret; the game does not see the keys while editing.
    tap(&mut sim, Key::Left);
    tap(&mut sim, Key::Backspace);
    assert_eq!(text(&sim, "player_name"), "Ada✓");
    assert_eq!(sim.state.ui_system.text_edit().unwrap().0, 3);
    tap(&mut sim, Key::Enter);
    assert_eq!(text(&sim, "submitted"), "Ada✓");
    assert_eq!(focused(&sim), None, "submitting ends editing");
    // The caret and the typed text were drawn.
    let field = id(&sim, "Name Field");
    let shown = sim
        .state
        .world
        .get::<ember_runtime::core::ui::UiTextField>(field)
        .unwrap()
        .text
        .clone();
    assert_eq!(shown, "Ada✓");

    // The max length (16 characters) holds.
    click_on(&mut sim, "Name Field");
    typed(&mut sim, &"z".repeat(40));
    assert_eq!(text(&sim, "player_name").chars().count(), 16);
    tap(&mut sim, Key::Escape);
    assert_eq!(focused(&sim), None, "Escape cancels editing");
    assert!(int(&sim, "cancels") >= 1);
    assert_eq!(
        int(&sim, "escapes"),
        0,
        "the text field kept Escape from the game"
    );

    // Toggle the minimap off.
    assert!(flag(&sim, "show_minimap"));
    click_on(&mut sim, "Minimap Toggle");
    assert!(!flag(&sim, "show_minimap"));
    assert!(!visible(&sim, "Checkmark"));

    // A click on empty space reaches the game and clears the focus.
    click(&mut sim, Vec2::new(30.0, 690.0));
    assert_eq!(int(&sim, "game_clicks"), 1);
    assert!(!flag(&sim, "over_ui"));

    // Start the game.
    click_on(&mut sim, "Start Button");
    assert!(flag(&sim, "started"));
    assert_eq!(int(&sim, "start_clicks"), 1);
    assert!(!visible(&sim, "Main Menu"));
    assert!(visible(&sim, "HUD") && visible(&sim, "Health Fill"));
    assert!(!visible(&sim, "Minimap"), "the toggle hid the minimap");
    assert_eq!(
        int(&sim, "game_clicks"),
        1,
        "the Start click stayed in the UI"
    );
    // Gameplay clicks now reach the game (shooting).
    click(&mut sim, Vec2::new(640.0, 360.0));
    assert_eq!(int(&sim, "game_clicks"), 2);
    assert_eq!(int(&sim, "ammo"), 29);
    sim.step_frames(60, DT);
    assert!(float(&sim, "health") < 100.0);
    assert_no_errors(&sim);
}

#[test]
fn input_method_compositions_show_in_the_field_until_committed() {
    let mut sim = demo();
    click_on(&mut sim, "Name Field");
    typed(&mut sim, "Ad");
    // The input method composes: shown at the caret, not yet part of the text.
    sim.state.input.set_composition("にほ", Some("に".len()));
    sim.step_frames(1, DT);
    assert!(
        shows_text(&sim, "Adにほ"),
        "the composition is drawn at the caret"
    );
    assert_eq!(text(&sim, "player_name"), "Ad", "not committed");
    // Composing in the middle of the text.
    tap(&mut sim, Key::Left);
    assert!(shows_text(&sim, "Aにほd"));
    // Committing: the composition ends and its text is typed.
    sim.state.input.set_composition("", None);
    typed(&mut sim, "日本");
    assert!(shows_text(&sim, "A日本d"));
    assert_eq!(text(&sim, "player_name"), "A日本d");
    assert!(!shows_text(&sim, "A日本にほd"));
    assert_no_errors(&sim);
}

#[test]
fn keyboard_only_navigation() {
    let mut sim = demo();
    // Park the pointer away from the UI.
    sim.state.input.set_mouse_position(Vec2::new(5.0, 5.0));
    assert_eq!(focused(&sim).as_deref(), Some("Start Button"));
    tap(&mut sim, Key::Down);
    assert_eq!(focused(&sim).as_deref(), Some("Options Button"));
    tap(&mut sim, Key::Down);
    assert_eq!(focused(&sim).as_deref(), Some("Quit Button"));
    tap(&mut sim, Key::Down);
    assert_eq!(focused(&sim).as_deref(), Some("Volume Slider"));
    // Left/right adjust a focused slider by its step instead of moving the focus.
    tap(&mut sim, Key::Right);
    assert!((float(&sim, "volume") - 0.85).abs() < 1e-6);
    tap(&mut sim, Key::Left);
    tap(&mut sim, Key::Left);
    assert!((float(&sim, "volume") - 0.75).abs() < 1e-6);
    assert_eq!(focused(&sim).as_deref(), Some("Volume Slider"));
    // Holding a key repeats after a delay.
    sim.state.input.press_key(Key::Left);
    sim.step_frames(40, DT);
    sim.state.input.release_key(Key::Left);
    sim.step_frames(1, DT);
    let v = float(&sim, "volume");
    assert!(v < 0.75 - 0.05 * 3.0, "repeat: {v}");
    tap(&mut sim, Key::Down);
    assert_eq!(focused(&sim).as_deref(), Some("Quality Dropdown"));
    // Enter opens the list on the current option; arrows move the highlight (scrolling the
    // list past its five visible rows), Enter picks it.
    tap(&mut sim, Key::Enter);
    let quality = id(&sim, "Quality Dropdown");
    assert_eq!(sim.state.ui_system.open_dropdown(), Some(quality));
    assert_eq!(highlight(&sim), Some(3));
    tap(&mut sim, Key::Down);
    tap(&mut sim, Key::Down);
    assert_eq!(highlight(&sim), Some(5));
    assert!(
        sim.state.ui_system.open_list().unwrap().scroll > 0.0,
        "scrolled to the row"
    );
    tap(&mut sim, Key::Enter);
    assert_eq!(text(&sim, "quality"), "Cinematic");
    assert_eq!(int(&sim, "quality_index"), 5);
    assert_eq!(sim.state.ui_system.open_dropdown(), None);
    assert_eq!(focused(&sim).as_deref(), Some("Quality Dropdown"));
    assert!(shows_text(&sim, "Cinematic"), "the label shows the choice");
    // Escape closes the list without choosing; neither the game nor the pause menu sees it.
    tap(&mut sim, Key::Space);
    tap(&mut sim, Key::Up);
    assert_eq!(highlight(&sim), Some(4));
    tap(&mut sim, Key::Escape);
    assert_eq!(sim.state.ui_system.open_dropdown(), None);
    assert_eq!(text(&sim, "quality"), "Cinematic");
    assert_eq!(int(&sim, "quality_changes"), 1);
    assert_eq!(int(&sim, "escapes"), 0, "the open list kept Escape");
    tap(&mut sim, Key::Down);
    assert_eq!(focused(&sim).as_deref(), Some("Name Field"));
    // Focusing a text field by keyboard selects its text; typing replaces it.
    typed(&mut sim, "Kay");
    assert_eq!(text(&sim, "player_name"), "Kay");
    tap(&mut sim, Key::Down);
    assert_eq!(focused(&sim).as_deref(), Some("Minimap Toggle"));
    tap(&mut sim, Key::Space);
    assert!(!flag(&sim, "show_minimap"), "Space submits");
    tap(&mut sim, Key::Enter);
    assert!(flag(&sim, "show_minimap"), "Enter submits");
    // Tab cycles in reading order (wrapping to the top), Shift+Tab goes back.
    tap(&mut sim, Key::Tab);
    assert_eq!(focused(&sim).as_deref(), Some("Start Button"));
    sim.state.input.press_key(Key::Shift);
    tap(&mut sim, Key::Tab);
    sim.state.input.release_key(Key::Shift);
    assert_eq!(focused(&sim).as_deref(), Some("Minimap Toggle"));
    for _ in 0..6 {
        tap(&mut sim, Key::Up);
    }
    assert_eq!(focused(&sim).as_deref(), Some("Start Button"));
    tap(&mut sim, Key::Up);
    assert_eq!(
        focused(&sim).as_deref(),
        Some("Start Button"),
        "no wrap upwards"
    );
    tap(&mut sim, Key::Enter);
    assert!(flag(&sim, "started"));
    assert_eq!(int(&sim, "start_clicks"), 1);

    // Pause with Escape: the pause menu takes the focus; navigate and resume.
    tap(&mut sim, Key::Escape);
    assert!(flag(&sim, "paused"));
    assert_eq!(
        int(&sim, "escapes"),
        1,
        "navigation keys still reach the game"
    );
    assert!(visible(&sim, "Pause Menu"));
    assert_eq!(focused(&sim).as_deref(), Some("Resume Button"));
    tap(&mut sim, Key::Down);
    assert_eq!(focused(&sim).as_deref(), Some("Main Menu Button"));
    tap(&mut sim, Key::Up);
    tap(&mut sim, Key::Enter);
    assert_eq!(int(&sim, "resume_clicks"), 1);
    assert!(!flag(&sim, "paused") && !visible(&sim, "Pause Menu"));
    // Back to the main menu through the pause menu.
    tap(&mut sim, Key::Escape);
    tap(&mut sim, Key::Down);
    tap(&mut sim, Key::Enter);
    assert!(!flag(&sim, "started"));
    assert!(visible(&sim, "Main Menu"));
    assert_eq!(focused(&sim).as_deref(), Some("Start Button"));
    assert_eq!(int(&sim, "game_clicks"), 0);
    assert_eq!(int(&sim, "quit_clicks"), 0);
    assert_no_errors(&sim);
}

fn highlight(sim: &Simulation) -> Option<usize> {
    sim.state.ui_system.open_list().map(|o| o.highlighted)
}

/// Does a retained text box show `s` this frame?
fn shows_text(sim: &Simulation, s: &str) -> bool {
    sim.state
        .ui
        .iter()
        .any(|c| matches!(c, UiCommand::TextBox(t) if t.style.text() == s))
}

/// Screen centre of row `i` of the open dropdown list.
fn row_center(sim: &Simulation, i: usize) -> Vec2 {
    let layout = sim.state.ui_system.layout().unwrap();
    let open = sim.state.ui_system.open_list().expect("a list is open");
    let g = ember_runtime::ui::dropdown::geometry(&sim.state.world, layout, open).unwrap();
    layout.to_screen(g.node, g.row_rect(i).center()).unwrap()
}

#[test]
fn dropdown_with_the_pointer() {
    let mut sim = demo();
    let quality = id(&sim, "Quality Dropdown");
    assert!(
        shows_text(&sim, "High"),
        "the label shows the selected option"
    );
    click_on(&mut sim, "Quality Dropdown");
    assert_eq!(sim.state.ui_system.open_dropdown(), Some(quality));
    assert_eq!(focused(&sim).as_deref(), Some("Quality Dropdown"));
    // The open list is drawn (its first five rows).
    assert!(shows_text(&sim, "Very Low") && shows_text(&sim, "Ultra"));
    assert!(!shows_text(&sim, "Custom"), "beyond the visible rows");

    // The highlight follows the pointer; the wheel scrolls the list (and not the game).
    let p = row_center(&sim, 1);
    move_to(&mut sim, p);
    assert_eq!(highlight(&sim), Some(1));
    assert!(sim.state.ui_system.pointer_over_ui());
    sim.state.input.add_scroll(Vec2::new(0.0, -3.0));
    sim.step_frames(1, DT);
    assert!(sim.state.ui_system.open_list().unwrap().scroll > 0.0);
    assert!(shows_text(&sim, "Custom"));
    // Click the last option.
    let p = row_center(&sim, 6);
    click(&mut sim, p);
    assert_eq!(text(&sim, "quality"), "Custom");
    assert_eq!(int(&sim, "quality_index"), 6);
    assert_eq!(sim.state.ui_system.open_dropdown(), None);
    assert!(shows_text(&sim, "Custom"));

    // Reopened, the list scrolls to the selection: rows 2..=6 show.
    click_on(&mut sim, "Quality Dropdown");
    assert_eq!(highlight(&sim), Some(6));
    assert!(!shows_text(&sim, "Low") && shows_text(&sim, "Medium"));
    // The list covers the name field below it: a click on a row picks the row only.
    let p = row_center(&sim, 2);
    let (field_min, field_size) = rect(&sim, "Name Field");
    assert!(
        p.y > field_min.y && p.y < field_min.y + field_size.y,
        "row 2 lies over the field: {p} vs {field_min} {field_size}"
    );
    click(&mut sim, p);
    assert_eq!(text(&sim, "quality"), "Medium");
    assert_eq!(focused(&sim).as_deref(), Some("Quality Dropdown"));

    // A click outside closes the list and is consumed; so is a click on the dropdown.
    click_on(&mut sim, "Quality Dropdown");
    click(&mut sim, Vec2::new(30.0, 690.0));
    assert_eq!(sim.state.ui_system.open_dropdown(), None);
    assert_eq!(
        int(&sim, "game_clicks"),
        0,
        "the closing click stayed in the UI"
    );
    click_on(&mut sim, "Quality Dropdown");
    assert!(sim.state.ui_system.open_dropdown().is_some());
    click_on(&mut sim, "Quality Dropdown");
    assert_eq!(
        sim.state.ui_system.open_dropdown(),
        None,
        "clicking it again closes"
    );
    assert_eq!(int(&sim, "quality_changes"), 2);

    // Scripts drive it too; a hidden dropdown closes its list.
    click_on(&mut sim, "Quality Dropdown");
    sim.state
        .world
        .get_mut::<UiRect>(id(&sim, "Main Menu"))
        .unwrap()
        .visible = false;
    sim.step_frames(2, DT);
    assert_eq!(sim.state.ui_system.open_dropdown(), None);
    assert_no_errors(&sim);
}

#[test]
fn quit_button_requests_exit() {
    let mut sim = demo();
    click_on(&mut sim, "Quit Button");
    assert_eq!(int(&sim, "quit_clicks"), 1);
    assert!(sim.state.quit_requested);
}

/// A scroll view built in code: the wheel scrolls it (and is hidden from the game), dragging
/// the content scrolls it without clicking what is under the pointer.
#[test]
fn scroll_view_wheel_and_drag() {
    let mut w = World::new();
    let canvas = w.spawn_named("Canvas");
    w.insert(
        canvas,
        UiCanvas {
            scale_mode: UiScaleMode::ConstantPixelSize,
            ..UiCanvas::default()
        },
    )
    .unwrap();
    let view = w.spawn_named("View");
    w.set_parent(view, Some(canvas)).unwrap();
    w.insert(
        view,
        UiRect {
            anchor_min: Vec2::ZERO,
            anchor_max: Vec2::ZERO,
            pivot: Vec2::ZERO,
            position: Vec2::new(100.0, 100.0),
            size: Vec2::new(200.0, 200.0),
            ..UiRect::default()
        },
    )
    .unwrap();
    w.insert(view, UiImage::default()).unwrap();
    let content = w.spawn_named("Content");
    w.set_parent(content, Some(view)).unwrap();
    w.insert(
        content,
        UiRect {
            anchor_min: Vec2::ZERO,
            anchor_max: Vec2::new(1.0, 0.0),
            pivot: Vec2::ZERO,
            size: Vec2::new(0.0, 1000.0),
            ..UiRect::default()
        },
    )
    .unwrap();
    let button = w.spawn_named("Item");
    w.set_parent(button, Some(content)).unwrap();
    w.insert(button, UiRect::stretch()).unwrap();
    w.insert(button, ember_runtime::core::ui::UiButton::default())
        .unwrap();
    w.insert(
        view,
        UiScrollView {
            content,
            ..UiScrollView::default()
        },
    )
    .unwrap();
    let scene = SceneFile::from_world(&w, "Scroll", SceneSettings::default());
    let dir = tempfile::tempdir().unwrap();
    let assets: Arc<dyn AssetSource> = Arc::new(FsAssetSource::new(dir.path()));
    let mut sim = Simulation::new(
        &scene,
        assets,
        Audio::silent(),
        &ember_runtime::core::project::SimulationSettings::default(),
    )
    .unwrap();
    sim.state.screen_size = Vec2::new(800.0, 600.0);
    sim.start();
    sim.step_frames(1, DT);
    let offset = |sim: &Simulation| sim.state.world.get::<UiScrollView>(view).unwrap().offset;
    sim.state.input.set_mouse_position(Vec2::new(200.0, 200.0));
    sim.state.input.add_scroll(Vec2::new(0.0, -2.0));
    sim.step_frames(1, DT);
    assert_eq!(offset(&sim), Vec2::new(0.0, 80.0));
    assert!(sim.state.ui_system.scroll_consumed());
    // Scrolling past the end clamps to the content.
    sim.state.input.add_scroll(Vec2::new(0.0, -100.0));
    sim.step_frames(1, DT);
    assert_eq!(offset(&sim), Vec2::new(0.0, 800.0));
    // Drag up by 50 px from the top: the button under the pointer is not clicked.
    sim.state.input.add_scroll(Vec2::new(0.0, 100.0));
    sim.step_frames(1, DT);
    assert_eq!(offset(&sim), Vec2::ZERO);
    sim.state.input.press_mouse(MouseButton::Left);
    sim.step_frames(1, DT);
    assert_eq!(sim.state.ui_system.pressed(), Some(button));
    sim.state.input.set_mouse_position(Vec2::new(200.0, 150.0));
    sim.step_frames(1, DT);
    assert_eq!(offset(&sim), Vec2::new(0.0, 50.0));
    assert_eq!(
        sim.state.ui_system.pressed(),
        None,
        "the press became a drag"
    );
    sim.state.input.release_mouse(MouseButton::Left);
    sim.step_frames(1, DT);
    assert!(!sim.state.ui_system.clicked(button));
    // A plain click on the item clicks it.
    sim.state.input.press_mouse(MouseButton::Left);
    sim.step_frames(1, DT);
    sim.state.input.release_mouse(MouseButton::Left);
    sim.step_frames(1, DT);
    assert!(sim.state.ui_system.clicked(button));
    // Scroll bars are drawn above the content.
    // The scroll bar is batched with the view's background (same texture, no clip).
    let vertices: usize = sim
        .state
        .ui
        .iter()
        .map(|c| match c {
            UiCommand::Mesh(m) => m.vertices.len(),
            _ => 0,
        })
        .sum();
    assert_eq!(vertices, 8, "background + scroll bar");
}

fn click_on(sim: &mut Simulation, name: &str) {
    let p = center(sim, name);
    click(sim, p);
}

fn hover_on(sim: &mut Simulation, name: &str) {
    let p = center(sim, name);
    move_to(sim, p);
}

/// A scene with a pixel canvas, a button (named "Button") and a scripted entity running
/// `source` as `scripts/t.spk`.
fn scripted_ui(source: &str, script_on_button: bool) -> Simulation {
    use ember_runtime::core::Script;
    use ember_runtime::core::pak::{PakAssetSource, PakWriter};
    let mut w = World::new();
    let canvas = w.spawn_named("Canvas");
    w.insert(
        canvas,
        UiCanvas {
            scale_mode: UiScaleMode::ConstantPixelSize,
            ..UiCanvas::default()
        },
    )
    .unwrap();
    let button = w.spawn_named("Button");
    w.set_parent(button, Some(canvas)).unwrap();
    w.insert(
        button,
        UiRect::centered(Vec2::ZERO, Vec2::new(200.0, 100.0)),
    )
    .unwrap();
    w.insert(button, UiImage::default()).unwrap();
    w.insert(button, ember_runtime::core::ui::UiButton::default())
        .unwrap();
    let host = if script_on_button { button } else { canvas };
    w.insert(host, Script::new("scripts/t.spk")).unwrap();
    let scene = SceneFile::from_world(&w, "T", SceneSettings::default());
    let mut pak = PakWriter::new();
    pak.add("scripts/t.spk", source.as_bytes().to_vec())
        .unwrap();
    let assets: Arc<dyn AssetSource> =
        Arc::new(PakAssetSource::from_bytes(pak.to_bytes()).unwrap());
    let mut sim = Simulation::new(
        &scene,
        assets,
        Audio::silent(),
        &ember_runtime::core::project::SimulationSettings::default(),
    )
    .unwrap();
    sim.state.screen_size = Vec2::new(800.0, 600.0);
    sim.start();
    sim.step_frames(1, DT);
    sim
}

fn errors(sim: &Simulation) -> Vec<String> {
    sim.state
        .log
        .entries()
        .filter(|e| e.level == LogLevel::Error || e.level == LogLevel::Warn)
        .map(|e| e.message.clone())
        .collect()
}

#[test]
fn ui_bindings_validate_arguments() {
    let cases = [
        (
            "ui.set_fill(world.find(\"Button\"), math.sqrt(-1.0))",
            "finite",
        ),
        ("ui.set_value(world.find(\"Button\"), 1.0)", "ui_slider"),
        ("ui.set_text(world.find(\"Canvas\"), \"x\")", "ui_text"),
        (
            "ui.set_image(world.find(\"Button\"), \"../secret.png\")",
            "invalid asset path",
        ),
        (
            "ui.focus(world.find(\"Canvas\"))",
            "not an interactive UI element",
        ),
        (
            "ui.set_on(world.find(\"nobody\"), true)",
            "entity is not set",
        ),
        (
            "ui.image(\"missing.png\", vec2(0, 0), vec2(1, 1), vec3(1, 1, 1), 1.0)",
            "cannot load image",
        ),
        (
            "ui.text_font(\"x\", \"fonts/none.ttf\", vec2(0, 0), 12.0, vec3(1, 1, 1))",
            "cannot load font",
        ),
        (
            "ui.button(\"\", \"x\", vec2(0, 0), vec2(1, 1))",
            "button id",
        ),
        (
            "ui.set_position(world.find(\"Button\"), vec2(math.sqrt(-1.0), 0))",
            "finite",
        ),
        (
            "ui.is_interactable(world.find(\"Canvas\"))",
            "button, toggle",
        ),
    ];
    for (call, expected) in cases {
        let src = format!("fn on_start() {{\n    {call}\n}}\n");
        let sim = scripted_ui(&src, false);
        let errs = errors(&sim);
        assert!(
            errs.iter().any(|e| e.contains(expected)),
            "`{call}` should fail with `{expected}`; log: {errs:?}"
        );
    }
}

#[test]
fn ui_hooks_bubble_to_the_nearest_script() {
    let src = r#"
export var clicks: int = 0
export var hovers: int = 0
export var last: entity
fn on_ui_click(e: entity) {
    clicks += 1
    last = e
}
fn on_ui_hover(e: entity, entered: bool) {
    if entered {
        hovers += 1
    }
}
"#;
    // On an ancestor (the canvas) and on the element itself.
    for on_button in [false, true] {
        let mut sim = scripted_ui(src, on_button);
        let host = if on_button {
            sim.state.world.find_by_name("Button").unwrap()
        } else {
            sim.state.world.find_by_name("Canvas").unwrap()
        };
        let button = sim.state.world.find_by_name("Button").unwrap();
        sim.state.input.set_mouse_position(Vec2::new(400.0, 300.0));
        sim.step_frames(1, DT);
        sim.state.input.press_mouse(MouseButton::Left);
        sim.step_frames(1, DT);
        // Released outside: no click.
        sim.state.input.set_mouse_position(Vec2::new(10.0, 10.0));
        sim.state.input.release_mouse(MouseButton::Left);
        sim.step_frames(1, DT);
        sim.state.input.set_mouse_position(Vec2::new(400.0, 300.0));
        sim.state.input.press_mouse(MouseButton::Left);
        sim.step_frames(1, DT);
        sim.state.input.release_mouse(MouseButton::Left);
        sim.step_frames(1, DT);
        let get = |n: &str| sim.state.script_export(host, n).unwrap();
        assert_eq!(get("clicks"), Value::Int(1));
        assert_eq!(get("hovers"), Value::Int(2));
        assert_eq!(get("last"), Value::Entity(button.0));
        assert!(errors(&sim).is_empty(), "{:?}", errors(&sim));
    }
}

#[test]
fn immediate_button_clicks_and_captures_the_pointer() {
    let src = r#"
export var clicks: int = 0
export var game_clicks: int = 0
fn on_update(dt: float) {
    if ui.button("ok", "OK", vec2(20, 20), vec2(100, 40)) {
        clicks += 1
    }
    if input.mouse_pressed(0) {
        game_clicks += 1
    }
}
"#;
    let mut sim = scripted_ui(src, false);
    let host = sim.state.world.find_by_name("Canvas").unwrap();
    let get = |sim: &Simulation, n: &str| sim.state.script_export(host, n).unwrap();
    let click_at = |sim: &mut Simulation, p: Vec2| {
        sim.state.input.set_mouse_position(p);
        sim.step_frames(1, DT);
        sim.state.input.press_mouse(MouseButton::Left);
        sim.step_frames(1, DT);
        sim.state.input.release_mouse(MouseButton::Left);
        sim.step_frames(1, DT);
    };
    click_at(&mut sim, Vec2::new(60.0, 40.0));
    assert_eq!(get(&sim, "clicks"), Value::Int(1));
    assert_eq!(
        get(&sim, "game_clicks"),
        Value::Int(0),
        "the button captured the click"
    );
    // The button is drawn (a rect and its label).
    assert!(
        sim.state
            .ui
            .iter()
            .any(|c| matches!(c, UiCommand::TextBox(t) if t.style.text() == "OK"))
    );
    // Elsewhere: the game gets the click, the button does not.
    click_at(&mut sim, Vec2::new(700.0, 500.0));
    assert_eq!(get(&sim, "clicks"), Value::Int(1));
    assert_eq!(get(&sim, "game_clicks"), Value::Int(1));
    // Pressing outside and releasing over it is not a click.
    sim.state.input.set_mouse_position(Vec2::new(700.0, 500.0));
    sim.state.input.press_mouse(MouseButton::Left);
    sim.step_frames(1, DT);
    sim.state.input.set_mouse_position(Vec2::new(60.0, 40.0));
    sim.step_frames(1, DT);
    sim.state.input.release_mouse(MouseButton::Left);
    sim.step_frames(1, DT);
    assert_eq!(get(&sim, "clicks"), Value::Int(1));
    assert!(errors(&sim).is_empty(), "{:?}", errors(&sim));
}

/// On a HiDPI display the host gives logical pixels and a scale factor: the UI lays out in
/// logical pixels (no double scaling), text is measured at its physical size, and typed
/// text reaches a focused field through `InputState::push_text` without reaching scripts.
#[test]
fn hidpi_layout_is_logical_and_typed_text_is_shared() {
    let mut normal = demo();
    let mut hidpi = demo();
    hidpi.state.scale_factor = 2.0;
    hidpi.step_frames(1, DT);
    normal.step_frames(1, DT);
    assert_eq!(rect(&normal, "Start Button"), rect(&hidpi, "Start Button"));
    let label = |sim: &Simulation| {
        sim.state
            .ui
            .iter()
            .find_map(|c| match c {
                UiCommand::TextBox(t) if t.style.text() == "Start" => Some(t.style.size),
                _ => None,
            })
            .unwrap()
    };
    assert!(
        (label(&normal) - label(&hidpi)).abs() < 1e-3,
        "logical sizes match"
    );
    // The host scales HUD commands to physical pixels: twice the size at 2x.
    let physical = ember_runtime::hud::scale_commands(
        &hidpi.state.ui,
        hidpi.state.screen_size,
        hidpi.state.screen_size * 2.0,
    );
    let big = physical
        .iter()
        .find_map(|c| match c {
            UiCommand::TextBox(t) if t.style.text() == "Start" => Some(t.style.size),
            _ => None,
        })
        .unwrap();
    assert!((big - 2.0 * label(&hidpi)).abs() < 1e-3);
    // Clicks use logical coordinates.
    click_on(&mut hidpi, "Name Field");
    assert_eq!(focused(&hidpi).as_deref(), Some("Name Field"));
    hidpi.state.input.push_text("Zoë");
    hidpi.step_frames(1, DT);
    assert_eq!(text(&hidpi, "player_name"), "Zoë");
    assert!(hidpi.state.ui_system.keyboard_captured());
    assert!(
        hidpi
            .state
            .ui_system
            .unconsumed_input(&hidpi.state.input)
            .is_some()
    );
}

#[test]
fn right_to_left_text_fields_edit_in_reading_order() {
    let mut sim = demo();
    click_on(&mut sim, "Name Field");
    typed(&mut sim, "שלום");
    assert_eq!(text(&sim, "player_name"), "שלום");
    assert_eq!(sim.state.ui_system.text_edit().unwrap().0, 4);
    // Hebrew reads right to left: the right arrow moves the caret back towards the start.
    tap(&mut sim, Key::Right);
    assert_eq!(sim.state.ui_system.text_edit().unwrap().0, 3);
    tap(&mut sim, Key::Backspace);
    assert_eq!(text(&sim, "player_name"), "שלם");
    tap(&mut sim, Key::Left);
    assert_eq!(sim.state.ui_system.text_edit().unwrap().0, 3, "the end");
    // The paragraph starts at the right edge: a click there puts the caret at the start,
    // a click left of the text at the end.
    let (min, size) = rect(&sim, "Name Text");
    click(
        &mut sim,
        Vec2::new(min.x + size.x - 2.0, min.y + size.y * 0.5),
    );
    assert_eq!(sim.state.ui_system.text_edit().unwrap().0, 0);
    click(&mut sim, Vec2::new(min.x + 2.0, min.y + size.y * 0.5));
    assert_eq!(sim.state.ui_system.text_edit().unwrap().0, 3);
    assert_no_errors(&sim);
}
