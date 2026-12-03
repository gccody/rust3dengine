//! Plays the Getting Started tutorial (`docs/getting-started.md`) the way a newcomer
//! follows it, with the editor operations its steps name — Create → Player Character, the
//! suggested script templates, Create → Game UI → Text, a trigger cube with the Hazard
//! template — and the tutorial's own finished `game.spk`, copied from the document.
//!
//! The tutorial is the first thing new users try, and every one of its steps used to be
//! checked by hand only: a renamed preset, a changed template or a script that no longer
//! compiles broke it silently. The scripts are type-checked by `ember-runtime`'s
//! documentation test; this plays the game they make.

use ember_runtime::core::glam::{Vec2, Vec3};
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

fn health(core: &EditorCore, player: &str) -> f64 {
    let sim = &core.play.as_ref().unwrap().sim;
    let id = sim.state.world.find_by_name(player).unwrap();
    match sim.state.script_export(id, "health") {
        Some(Value::Float(h)) => h,
        other => panic!("health: {other:?}"),
    }
}

/// Where an entity of the running game is.
fn position(core: &mut EditorCore, name: &str) -> Vec3 {
    let w = game(core);
    let id = w.find_by_name(name).unwrap();
    w.global_transform(id).translation()
}

/// Holds the arrow keys that walk `player` towards `target` (a player who keeps
/// walking into the lava) for one frame.
fn walk_towards(core: &mut EditorCore, player: &str, target: Vec3) {
    let sim = &mut core.play.as_mut().unwrap().sim;
    let id = sim.state.world.find_by_name(player).unwrap();
    let d = target - sim.state.world.global_transform(id).translation();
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

/// The player the tutorial makes: its step 3 capsule, or the rolling ball it offers
/// instead (renamed, as testers do: the game finds the player by its tag).
#[derive(Clone, Copy, Debug)]
enum PlayerKind {
    Capsule,
    Ball,
}

/// The lava slab of step 9: its near edge is at x = 2.5.
const LAVA_AT: Vec3 = Vec3::new(4.0, 0.05, 0.0);
const LAVA_SCALE: Vec3 = Vec3::new(3.0, 0.1, 3.0);
const LAVA_EDGE_X: f32 = 2.5;

/// Step 3: the player, with its suggested script. Returns its name.
fn make_player(core: &mut EditorCore, ui: &mut UiState, kind: PlayerKind) -> &'static str {
    match kind {
        PlayerKind::Capsule => {
            let player = create(core, ui, "Player Character", "Player");
            assert!(
                core.world
                    .get::<Tags>(player)
                    .unwrap()
                    .0
                    .contains(&"player".to_string()),
                "already tagged player"
            );
            attach_suggested(core, ui, player, "Player controller");
            set_transform(core, player, Vec3::new(0.0, 1.0, 1.2), Vec3::ONE);
            "Player"
        }
        PlayerKind::Ball => {
            let ball = create(core, ui, "Physics Sphere", "Ball");
            core.edit("Tag", |w, _| {
                w.insert(ball, Tags(vec!["player".into()])).unwrap();
                Ok(())
            })
            .unwrap();
            attach_suggested(core, ui, ball, "Rolling ball");
            set_transform(core, ball, Vec3::new(0.0, 0.5, 1.2), Vec3::ONE);
            "Ball"
        }
    }
}

/// Step 9: the lava slab, a trigger made to reach up as the inspector suggests, with the
/// Hazard template.
fn make_lava(core: &mut EditorCore, ui: &mut UiState, reach_up: bool) -> EntityId {
    let lava = create(core, ui, "Cube", "Lava");
    set_transform(core, lava, LAVA_AT, LAVA_SCALE);
    add_trigger(core, lava);
    // The inspector's note: a trigger only 9 cm above the floor, with the fix.
    let (problem, note) = super::trigger_note::note(&core.world, lava).expect("a note");
    assert!(problem.fixable(), "{problem:?}");
    assert!(note.contains("9 cm"), "{note}");
    if reach_up {
        assert!(
            core.trigger_reach_up(lava, crate::core::trigger_check::DEFAULT_REACH)
                .unwrap()
        );
        assert!(super::trigger_note::note(&core.world, lava).is_none());
        assert!(core.trigger_problems().is_empty());
    }
    attach_suggested(core, ui, lava, "Hazard");
    lava
}

fn the_tutorial_game_ends_in_the_lava_and_restarts(kind: PlayerKind) {
    let dir = tempfile::tempdir().unwrap();
    // 1. An "Empty 3D" project: camera, sun, floor and a cube.
    let mut core = EditorCore::open(dir.path(), true).unwrap();
    let mut ui = UiState::default();
    let doc = std::fs::read_to_string(
        std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../docs/getting-started.md"),
    )
    .unwrap();
    let scripts = tutorial_scripts();
    assert!(scripts.len() >= 5, "found only {} scripts", scripts.len());

    // 3–4. The player and its controller.
    let player = make_player(&mut core, &mut ui, kind);

    // 5. The camera follows the player.
    let camera = core.world.find_by_name("Main Camera").unwrap();
    attach_suggested(&mut core, &mut ui, camera, "Follow camera");

    // 6. A coin (out of the way: this game is lost, not won).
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

    // 7–8. The texts start empty; the script fills them. The message sits a quarter of
    // the way down the screen, above the player rather than on top of it.
    let score = core.create_ui(UiPreset::Text, None).unwrap();
    core.rename_entity(score, "Score").unwrap();
    let canvas = core.world.parent(score).unwrap();
    let message = core.create_ui(UiPreset::Text, Some(canvas)).unwrap();
    core.rename_entity(message, "Message").unwrap();
    assert!(core.world.get::<UiText>(score).unwrap().text.is_empty());
    assert!(
        doc.contains("**Size** to `1000`, `200`") && doc.contains("max** to `0.5`, `0.25`"),
        "the message step changed: update this test"
    );
    core.edit("Message rect", |w, _| {
        let mut r = w.get_mut::<UiRect>(message).unwrap();
        r.size = Vec2::new(1000.0, 200.0);
        r.anchor_min = Vec2::new(0.5, 0.25);
        r.anchor_max = r.anchor_min;
        Ok(())
    })
    .unwrap();
    {
        let r = core.world.get::<UiRect>(message).unwrap();
        // Centred on its anchor: its bottom edge stays above the screen's middle on a
        // 720 p screen and up (the player stands in the middle).
        let bottom = 0.25 * 720.0 + r.size.y * (1.0 - r.pivot.y) + r.position.y;
        assert!(bottom < 360.0, "message reaches {bottom} px down");
    }

    // 9. The lava.
    make_lava(&mut core, &mut ui, true);

    // The finished game script. The scene is not saved: R restarts the scene being
    // played, unsaved edits included (the file on disk is still the empty project's).
    let finished = scripts.last().unwrap();
    assert!(finished.contains("The lava got you!"), "{finished}");
    assert!(
        finished.contains("world.find_tagged(\"player\")")
            && !finished.contains("find(\"Player\")"),
        "the game finds the player by its tag"
    );
    core.write_script("scripts/game.spk", finished, true)
        .unwrap();
    attach_script(&mut core, &mut ui, canvas, "scripts/game.spk");
    // No checker warnings: every `world.find` names an entity of the scene.
    let lints: Vec<_> = core
        .lint_script_source("scripts/game.spk", finished)
        .into_iter()
        .filter(|d| d.message.contains("no entity is named"))
        .collect();
    assert!(lints.is_empty(), "{lints:#?}");
    // …while the version that looked the player up by name warns for a player named Ball.
    let by_name = finished.replace("world.find_tagged(\"player\")", "world.find(\"Player\")");
    let warned = core
        .lint_script_source("scripts/game.spk", &by_name)
        .iter()
        .any(|d| d.message.contains("no entity is named \"Player\""));
    assert_eq!(warned, player != "Player", "{player}");

    core.start_play().unwrap();
    core.step(10, DT).unwrap();
    assert_eq!(text(&mut core, "Score").0, "Coins: 0 / 1   Health: 3");
    assert!(!text(&mut core, "Message").1, "no message yet");
    let camera_start = position(&mut core, "Main Camera");
    let player_start = position(&mut core, player);

    // Keep walking into the lava: hit, thrown back, hit again… until it is over.
    let lava_at = Vec3::new(4.0, 1.0, 0.0);
    let mut frames = 0;
    let mut first_hit = None;
    while !text(&mut core, "Message").1 && frames < 1500 {
        walk_towards(&mut core, player, lava_at);
        frames += 1;
        if first_hit.is_none() && health(&core, player) < 3.0 {
            first_hit = Some(position(&mut core, player));
        }
    }
    assert_eq!(
        text(&mut core, "Message"),
        ("The lava got you!\nPress R to play again".to_string(), true),
        "{kind:?} after {frames} frames"
    );
    assert_eq!(health(&core, player), 0.0);
    assert_eq!(text(&mut core, "Score").0, "Coins: 0 / 1   Health: 0");
    // Three hits, each after the last one's invulnerability: a few seconds, not instant.
    assert!(frames > 60, "lost after only {frames} frames");
    // The trigger reaching up: the player is hurt as soon as its side meets the slab
    // (a 1 m ball or capsule, centre half a metre short of it), not only once it is well
    // onto the slab.
    let hit = first_hit.unwrap();
    assert!(
        hit.x < LAVA_EDGE_X - 0.3,
        "{kind:?} hurt only at x = {} (slab edge {LAVA_EDGE_X})",
        hit.x
    );
    // The camera came along.
    let moved = position(&mut core, "Main Camera") - camera_start;
    assert!(
        moved.x > 1.0,
        "{kind:?}: the camera stayed (moved {moved}; the player started at {player_start})"
    );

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
    assert_eq!(health(&core, player), 3.0);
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

#[test]
fn the_tutorial_game_with_the_capsule_ends_in_the_lava_and_restarts() {
    the_tutorial_game_ends_in_the_lava_and_restarts(PlayerKind::Capsule);
}

#[test]
fn the_tutorial_game_with_a_rolling_ball_named_ball_ends_in_the_lava_and_restarts() {
    the_tutorial_game_ends_in_the_lava_and_restarts(PlayerKind::Ball);
}

/// Sam's report: "the thin lava never fires for my ball". A trigger fires only where the
/// shapes overlap, and a 1 m ball standing on the floor dips only its lowest 7 cm into the
/// 10 cm slab: it is touched once the ball's centre is a quarter metre from the edge,
/// while the ball has covered the slab on screen long before. Reaching up makes the ball
/// touch it as soon as its side meets the slab (half a metre), like a solid slab.
#[test]
fn a_thin_lava_slab_is_touched_late_until_its_trigger_reaches_up() {
    let mut touched_at = Vec::new();
    for reach_up in [false, true] {
        let dir = tempfile::tempdir().unwrap();
        let mut core = EditorCore::open(dir.path(), true).unwrap();
        let mut ui = UiState::default();
        let player = make_player(&mut core, &mut ui, PlayerKind::Capsule);
        // Creep towards the slab so the touching distance can be measured.
        let id = core.world.find_by_name(player).unwrap();
        core.edit("Slow", |w, _| {
            let mut s = w.get_mut::<ember_runtime::core::Script>(id).unwrap();
            s.fields
                .insert("speed".into(), ember_runtime::core::FieldValue::Float(0.5));
            Ok(())
        })
        .unwrap();
        make_lava(&mut core, &mut ui, reach_up);
        // Problems are logged when play starts.
        core.start_play().unwrap();
        let warned = core
            .log
            .entries()
            .any(|e| e.message.contains("`Lava`") && e.message.contains("9 cm"));
        assert_eq!(warned, !reach_up);
        core.step(30, DT).unwrap();
        let mut at = None;
        for _ in 0..900 {
            walk_towards(&mut core, player, Vec3::new(4.0, 1.0, 1.2));
            if health(&core, player) < 3.0 {
                at = Some(position(&mut core, player).x);
                break;
            }
        }
        let x = at.unwrap_or_else(|| panic!("never hurt (reach up: {reach_up})"));
        touched_at.push(LAVA_EDGE_X - x);
    }
    let (thin, reaching) = (touched_at[0], touched_at[1]);
    // The capsule's lower hemisphere (radius 0.4–0.5) dips 7 cm into the slab.
    assert!(thin < 0.3, "thin slab touched {thin} m before its edge");
    assert!(
        reaching > 0.35,
        "reaching trigger touched {reaching} m before its edge"
    );
}
