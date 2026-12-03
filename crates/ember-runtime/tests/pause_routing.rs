//! The built-in pause menu against a real (headless) game.
//!
//! `ember-player` only maps window events to `pause_menu::MenuInput` and
//! forwards what `pause_menu::route_input` returns as `Routing::Forward`;
//! everything else — which events the game sees, pausing, dropping input
//! given to the paused game — is library code, tested here with the same
//! steps the player takes, so that keys pressed in the menu never arrive in
//! the game, held keys released in the menu are not stuck, and the game's
//! own time scale (and its own pause) survive the menu.

use std::sync::Arc;

use ember_runtime::Simulation;
use ember_runtime::audio::Audio;
use ember_runtime::core::assets::AssetSource;
use ember_runtime::core::glam::Vec2;
use ember_runtime::core::input::{Key, MouseButton};
use ember_runtime::core::pak::{PakAssetSource, PakWriter};
use ember_runtime::core::project::SimulationSettings;
use ember_runtime::core::scene::{SceneFile, SceneSettings};
use ember_runtime::core::{EntityId, Script, World};
use ember_runtime::pause_menu::{
    MenuButton, MenuInput, MenuLayout, PauseMenu, Routing, advance, route_input,
};

const DT: f64 = 1.0 / 60.0;

const PROBE: &str = r#"
    export var presses: int = 0
    export var fixed_presses: int = 0
    export var held: bool = false
    export var clicks: int = 0
    fn on_start() {
        time.set_scale(0.5)
    }
    fn on_update(dt: float) {
        if input.key_pressed("W") { presses += 1 }
        if input.key_pressed("Enter") { presses += 100 }
        if input.key_pressed("Down") { presses += 1000 }
        if input.mouse_pressed(0) { clicks += 1 }
        held = input.key_down("D")
    }
    fn on_fixed_update(dt: float) {
        if input.key_pressed("W") { fixed_presses += 1 }
    }
"#;

struct Game {
    sim: Simulation,
    menu: PauseMenu,
    probe: EntityId,
}

impl Game {
    fn new() -> Game {
        let mut w = PakWriter::new();
        w.add("probe.spk", PROBE.as_bytes().to_vec()).unwrap();
        let assets: Arc<dyn AssetSource> =
            Arc::new(PakAssetSource::from_bytes(w.to_bytes()).unwrap());
        let mut world = World::new();
        let probe = world.spawn_named("Probe");
        world.insert(probe, Script::new("probe.spk")).unwrap();
        let scene = SceneFile::from_world(&world, "Test", SceneSettings::default());
        let mut sim = Simulation::new(
            &scene,
            assets,
            Audio::silent(),
            &SimulationSettings::default(),
        )
        .unwrap();
        sim.state.screen_size = Vec2::new(1280.0, 720.0);
        sim.start();
        advance(&mut sim, DT);
        Game {
            sim,
            menu: PauseMenu::new(true),
            probe,
        }
    }

    /// What the player does with a window event: route it, forward it to
    /// the game's input when told to.
    fn send(&mut self, input: MenuInput) -> Routing {
        let routing = route_input(&mut self.menu, &mut self.sim, input);
        if routing == Routing::Forward {
            let state = &mut self.sim.state.input;
            match input {
                MenuInput::MousePressed => state.press_mouse(MouseButton::Left),
                MenuInput::MouseReleased => state.release_mouse(MouseButton::Left),
                MenuInput::PointerMoved(p) => state.set_mouse_position(p),
                _ => {}
            }
        }
        routing
    }

    fn press(&mut self, key: Key) -> Routing {
        let routing = self.send(MenuInput::KeyPressed {
            key: Some(key),
            repeat: false,
        });
        if routing == Routing::Forward {
            self.sim.state.input.press_key(key);
        }
        routing
    }

    fn release(&mut self, key: Key) -> Routing {
        let routing = self.send(MenuInput::KeyReleased);
        if routing == Routing::Forward {
            self.sim.state.input.release_key(key);
        }
        routing
    }

    fn frames(&mut self, n: usize) {
        for _ in 0..n {
            advance(&mut self.sim, DT);
        }
    }

    fn int(&self, name: &str) -> i64 {
        self.sim
            .state
            .script_export(self.probe, name)
            .and_then(|v| v.as_int())
            .unwrap_or_else(|| panic!("no export {name}"))
    }

    fn held(&self) -> bool {
        self.sim
            .state
            .script_export(self.probe, "held")
            .and_then(|v| v.as_bool())
            .unwrap()
    }
}

#[test]
fn keys_pressed_in_the_menu_never_reach_the_game() {
    let mut g = Game::new();
    // The game sees keys while the menu is closed.
    assert_eq!(g.press(Key::D), Routing::Forward);
    g.frames(1);
    assert!(g.held());

    // Escape opens the menu and pauses the game.
    assert_eq!(g.press(Key::Escape), Routing::Pause);
    assert!(g.menu.is_open() && g.sim.is_paused());
    let elapsed = g.sim.state.time.elapsed;
    // Keys pressed while it is open are the menu's.
    assert_eq!(g.press(Key::W), Routing::Swallow);
    assert_eq!(g.press(Key::Down), Routing::Swallow);
    assert_eq!(g.press(Key::Up), Routing::Swallow);
    assert_eq!(g.press(Key::Q), Routing::Swallow, "Q does not quit");
    // W, Down and Up each moved the selection: back to Resume.
    assert_eq!(g.press(Key::S), Routing::Swallow);
    assert_eq!(g.menu.highlighted(), MenuButton::Resume);
    assert_eq!(
        g.send(MenuInput::KeyPressed {
            key: Some(Key::W),
            repeat: true
        }),
        Routing::Swallow
    );
    assert_eq!(g.send(MenuInput::ScrollOrText), Routing::Swallow);
    // Releases still reach it: D is no longer held when the game resumes.
    assert_eq!(g.release(Key::D), Routing::Forward);
    assert_eq!(g.release(Key::W), Routing::Forward);
    assert_eq!(g.release(Key::S), Routing::Forward);
    g.frames(5);
    assert_eq!(g.sim.state.time.elapsed, elapsed, "the game stood still");

    // Enter on the highlighted Resume closes the menu.
    assert_eq!(g.press(Key::Enter), Routing::Resume);
    assert!(!g.menu.is_open() && !g.sim.is_paused());
    assert_eq!(g.release(Key::Enter), Routing::Forward);
    g.frames(6);
    assert!(g.sim.state.time.elapsed > elapsed);
    assert_eq!(g.int("presses"), 0, "no press from the menu arrived");
    assert_eq!(g.int("fixed_presses"), 0);
    assert!(!g.held(), "the release reached the game");

    // And the game gets its keys back.
    assert_eq!(g.press(Key::W), Routing::Forward);
    g.frames(4);
    assert_eq!(g.int("presses"), 1);
    assert_eq!(g.int("fixed_presses"), 1);
}

#[test]
fn clicks_in_the_menu_stay_in_the_menu() {
    let mut g = Game::new();
    let layout = MenuLayout::for_screen(g.sim.state.screen_size);
    let centre = |r: ember_runtime::pause_menu::MenuRect| r.pos + r.size * 0.5;
    g.press(Key::Escape);
    // Motion is forwarded (the game tracks the cursor), clicks are not.
    assert_eq!(
        g.send(MenuInput::PointerMoved(Vec2::new(3.0, 3.0))),
        Routing::Forward
    );
    assert_eq!(g.send(MenuInput::MousePressed), Routing::Swallow);
    assert_eq!(g.send(MenuInput::MouseReleased), Routing::Forward);
    g.send(MenuInput::PointerMoved(centre(layout.resume)));
    assert_eq!(g.send(MenuInput::MousePressed), Routing::Resume);
    assert_eq!(g.send(MenuInput::MouseReleased), Routing::Forward);
    g.frames(3);
    assert_eq!(g.int("clicks"), 0);
    // Closed: clicks are the game's.
    assert_eq!(g.send(MenuInput::MousePressed), Routing::Forward);
    g.frames(1);
    assert_eq!(g.int("clicks"), 1);
}

#[test]
fn quitting_takes_a_choice_and_a_confirmation() {
    let mut g = Game::new();
    g.press(Key::Escape);
    assert_eq!(g.press(Key::Q), Routing::Swallow);
    assert_eq!(g.press(Key::Down), Routing::Swallow);
    assert_eq!(g.press(Key::Enter), Routing::Quit);
}

#[test]
fn the_games_time_scale_and_own_pause_survive_the_menu() {
    let mut g = Game::new();
    assert_eq!(g.sim.state.time.time_scale, 0.5, "set by the game");
    g.press(Key::Escape);
    g.frames(3);
    g.press(Key::Escape);
    assert!(!g.sim.is_paused());
    g.frames(1);
    assert_eq!(g.sim.state.time.time_scale, 0.5);

    // The game paused itself (time scale 0, its own menu): the built-in
    // menu opening and closing on top does not unpause it.
    g.sim.state.time.time_scale = 0.0;
    g.frames(1);
    assert_eq!(g.press(Key::Escape), Routing::Pause);
    g.frames(2);
    assert_eq!(g.press(Key::Escape), Routing::Resume);
    g.frames(2);
    assert_eq!(g.sim.state.time.time_scale, 0.0);
    assert!(!g.sim.is_paused());
}

#[test]
fn a_disabled_menu_forwards_escape() {
    let mut g = Game::new();
    g.menu = PauseMenu::new(false);
    assert_eq!(g.press(Key::Escape), Routing::Forward);
    assert!(!g.sim.is_paused());
    // Hot reload found the game no longer uses Escape.
    g.menu.set_enabled(true);
    assert_eq!(g.press(Key::Escape), Routing::Pause);
}
