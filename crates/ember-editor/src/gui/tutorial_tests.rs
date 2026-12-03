//! Plays the Getting Started tutorial (`docs/getting-started.md`) the way a newcomer
//! follows it, with the editor operations its steps name — Create → Player Character, the
//! suggested script templates, Create → Game UI → Text, a trigger cube with the Hazard
//! template — and the tutorial's own finished `game.spk`, copied from the document.
//!
//! The tutorial is the first thing new users try, and every one of its steps used to be
//! checked by hand only: a renamed preset, a changed template or a script that no longer
//! compiles broke it silently. The scripts are type-checked by `ember-runtime`'s
//! documentation test; this plays the game they make.

use ember_runtime::core::glam::Vec3;
use ember_runtime::core::input::Key;
use ember_runtime::core::ui::{UiRect, UiText};
use ember_runtime::core::{Collider, EntityId, Tags, Transform, World};
use ember_runtime::spark::Value;

use super::commands::{attach_script, create_preset};
use super::state::UiState;
use crate::core::{EditorCore, UiPreset};
use crate::script_templates::{self, SCRIPT_TEMPLATES};

const DT: f64 = 1.0 / 60.0;

/// The ```spark blocks of the tutorial, in order.
fn tutorial_scripts() -> Vec<String> {
    let doc = std::fs::read_to_string(
        std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../docs/getting-started.md"),
    )
    .unwrap()
    .replace("\r\n", "\n");
    doc.split("```spark\n")
        .skip(1)
        .map(|b| b[..b.find("```").unwrap()].to_string())
        .collect()
}

/// Right-click → Attach new script… with the template the dialog suggests, which must be
/// `expected`.
fn attach_suggested(core: &mut EditorCore, ui: &mut UiState, id: EntityId, expected: &str) {
    let template = &SCRIPT_TEMPLATES[script_templates::suggested(&core.world, id)];
    assert_eq!(
        template.name,
        expected,
        "suggested for {}",
        core.world.name(id)
    );
    let path = format!(
        "scripts/{}.spk",
        super::commands::file_stem(&core.world.name(id))
    );
    core.write_script(&path, template.source, true).unwrap();
    attach_script(core, ui, id, &path);
}

/// The selected entity after a Create menu preset, renamed.
fn create(core: &mut EditorCore, ui: &mut UiState, preset: &str, name: &str) -> EntityId {
    create_preset(core, ui, preset, None);
    let id = core.selection.primary().unwrap();
    core.rename_entity(id, name).unwrap();
    id
}

fn set_transform(core: &mut EditorCore, id: EntityId, at: Vec3, scale: Vec3) {
    core.edit("Move", |w, _| {
        let mut t = w.get_mut::<Transform>(id).unwrap();
        t.translation = at;
        t.scale = scale;
        Ok(())
    })
    .unwrap();
}

/// Add Component → Collider, Is trigger ticked.
fn add_trigger(core: &mut EditorCore, id: EntityId) {
    core.edit("Trigger", |w, _| {
        w.insert(
            id,
            Collider {
                is_sensor: true,
                ..Collider::default()
            },
        )
        .unwrap();
        Ok(())
    })
    .unwrap();
}

fn game(core: &mut EditorCore) -> &mut World {
    &mut core.play.as_mut().unwrap().sim.state.world
}

fn text(core: &mut EditorCore, name: &str) -> (String, bool) {
    let w = game(core);
    let id = w.find_by_name(name).unwrap();
    let text = w.get::<UiText>(id).unwrap().text.clone();
    let visible = w.get::<UiRect>(id).unwrap().visible;
    (text, visible)
}

fn health(core: &EditorCore) -> f64 {
    let sim = &core.play.as_ref().unwrap().sim;
    let player = sim.state.world.find_by_name("Player").unwrap();
    match sim.state.script_export(player, "health") {
        Some(Value::Float(h)) => h,
        other => panic!("health: {other:?}"),
    }
}

/// Holds the arrow keys that walk the player towards `target` (a player who keeps
/// walking into the lava) for one frame.
fn walk_towards(core: &mut EditorCore, target: Vec3) {
    let sim = &mut core.play.as_mut().unwrap().sim;
    let player = sim.state.world.find_by_name("Player").unwrap();
    let d = target - sim.state.world.global_transform(player).translation();
    let input = &mut sim.state.input;
    for (key, on) in [
        (Key::Right, d.x > 0.2),
        (Key::Left, d.x < -0.2),
        (Key::Down, d.z > 0.2),
        (Key::Up, d.z < -0.2),
    ] {
        if on {
            input.press_key(key);
        } else {
            input.release_key(key);
        }
    }
    sim.step_frames(1, DT);
}

#[test]
fn the_tutorial_game_ends_in_the_lava_and_restarts() {
    let dir = tempfile::tempdir().unwrap();
    // 1. An "Empty 3D" project: camera, sun, floor and a cube.
    let mut core = EditorCore::open(dir.path(), true).unwrap();
    let mut ui = UiState::default();
    let scripts = tutorial_scripts();
    assert!(scripts.len() >= 5, "found only {} scripts", scripts.len());

    // 3–4. The player and its controller.
    let player = create(&mut core, &mut ui, "Player Character", "Player");
    assert!(
        core.world
            .get::<Tags>(player)
            .unwrap()
            .0
            .contains(&"player".to_string()),
        "already tagged player"
    );
    attach_suggested(&mut core, &mut ui, player, "Player controller");
    set_transform(&mut core, player, Vec3::new(0.0, 1.0, 1.2), Vec3::ONE);

    // 5. A coin (out of the way: this game is lost, not won).
    let coin = create(&mut core, &mut ui, "Cylinder", "Coin");
    set_transform(
        &mut core,
        coin,
        Vec3::new(-6.0, 0.5, -6.0),
        Vec3::new(0.6, 0.1, 0.6),
    );
    add_trigger(&mut core, coin);
    core.edit("Tag", |w, _| {
        w.insert(coin, Tags(vec!["coin".into()])).unwrap();
        Ok(())
    })
    .unwrap();
    attach_suggested(&mut core, &mut ui, coin, "Collectible");

    // 6–7. The texts start empty; the script fills them.
    let score = core.create_ui(UiPreset::Text, None).unwrap();
    core.rename_entity(score, "Score").unwrap();
    let canvas = core.world.parent(score).unwrap();
    let message = core.create_ui(UiPreset::Text, Some(canvas)).unwrap();
    core.rename_entity(message, "Message").unwrap();
    assert!(core.world.get::<UiText>(score).unwrap().text.is_empty());

    // 8. The lava.
    let lava = create(&mut core, &mut ui, "Cube", "Lava");
    set_transform(
        &mut core,
        lava,
        Vec3::new(4.0, 0.05, 0.0),
        Vec3::new(3.0, 0.1, 3.0),
    );
    add_trigger(&mut core, lava);
    attach_suggested(&mut core, &mut ui, lava, "Hazard");

    // 9. The finished game script. The scene is not saved: R restarts the scene being
    // played, unsaved edits included (the file on disk is still the empty project's).
    let finished = scripts.last().unwrap();
    assert!(finished.contains("The lava got you!"), "{finished}");
    core.write_script("scripts/game.spk", finished, true)
        .unwrap();
    attach_script(&mut core, &mut ui, canvas, "scripts/game.spk");

    core.start_play().unwrap();
    core.step(10, DT).unwrap();
    assert_eq!(text(&mut core, "Score").0, "Coins: 0 / 1   Health: 3");
    assert!(!text(&mut core, "Message").1, "no message yet");

    // Keep walking into the lava: hit, thrown back, hit again… until it is over.
    let lava_at = Vec3::new(4.0, 1.0, 0.0);
    let mut frames = 0;
    while !text(&mut core, "Message").1 && frames < 1200 {
        walk_towards(&mut core, lava_at);
        frames += 1;
    }
    assert_eq!(
        text(&mut core, "Message"),
        ("The lava got you!\nPress R to play again".to_string(), true),
        "after {frames} frames"
    );
    assert_eq!(health(&core), 0.0);
    assert_eq!(text(&mut core, "Score").0, "Coins: 0 / 1   Health: 0");
    // Three hits, each after the last one's invulnerability: a few seconds, not instant.
    assert!(frames > 60, "lost after only {frames} frames");

    // R restarts with full health and the message hidden.
    let input = &mut core.play.as_mut().unwrap().sim.state.input;
    for key in [Key::Right, Key::Left, Key::Up, Key::Down] {
        input.release_key(key);
    }
    input.press_key(Key::R);
    core.step(2, DT).unwrap();
    core.play
        .as_mut()
        .unwrap()
        .sim
        .state
        .input
        .release_key(Key::R);
    core.step(5, DT).unwrap();
    assert_eq!(health(&core), 3.0);
    assert!(!text(&mut core, "Message").1);
    assert_eq!(text(&mut core, "Score").0, "Coins: 0 / 1   Health: 3");
    let errors: Vec<_> = core
        .log
        .entries()
        .filter(|e| e.level == ember_runtime::LogLevel::Error)
        .map(|e| e.message.clone())
        .collect();
    assert!(errors.is_empty(), "{errors:#?}");
}
