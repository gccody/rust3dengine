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
            assert!(!core.world.has::<Tags>(ball), "a Physics Sphere has no tag");
            // Attaching the Rolling ball template tags it `player`, as the tutorial says.
            attach_suggested(core, ui, ball, "Rolling ball");
            assert_eq!(
                core.world.get::<Tags>(ball).map(|t| t.0.clone()),
                Some(vec!["player".to_string()])
            );
            set_transform(core, ball, Vec3::new(0.0, 0.5, 1.2), Vec3::ONE);
            "Ball"
        }
    }
}

/// Step 9: the lava slab (a trigger, 9 cm above the floor's top) with the Hazard
/// template, at `at` scaled `scale`.
fn make_lava_at(core: &mut EditorCore, ui: &mut UiState, at: Vec3, scale: Vec3) -> EntityId {
    let lava = create(core, ui, "Cube", "Lava");
    set_transform(core, lava, at, scale);
    add_trigger(core, lava);
    attach_suggested(core, ui, lava, "Hazard");
    lava
}

/// Step 9 as the tutorial does it. A thin slab sticking out of the floor fires: the
/// inspector has nothing to say about it.
fn make_lava(core: &mut EditorCore, ui: &mut UiState) -> EntityId {
    let lava = make_lava_at(core, ui, LAVA_AT, LAVA_SCALE);
    assert_eq!(super::trigger_note::note(core, lava).map(|n| n.1), None);
    assert!(
        core.trigger_problems().is_empty(),
        "{:?}",
        core.trigger_problems()
    );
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
    make_lava(&mut core, &mut ui);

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
    // The thin slab hurts the player before its centre reaches the edge (at full speed
    // it moves 10 cm per physics step; `a_thin_lava_slab_hurts_…` measures slowly).
    let hit = first_hit.unwrap();
    assert!(
        hit.x < LAVA_EDGE_X,
        "{kind:?} hurt only at x = {} (slab edge {LAVA_EDGE_X})",
        hit.x
    );
    // No warnings: nothing in the tutorial's scene is broken.
    let warnings: Vec<_> = core
        .log
        .entries()
        .filter(|e| e.level == ember_runtime::LogLevel::Warn && e.source == "editor")
        .map(|e| e.message.clone())
        .collect();
    assert!(warnings.is_empty(), "{warnings:#?}");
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

/// Makes the tutorial's level with `kind` and a lava slab at `at` scaled `scale`,
/// then plays it, walking the player (slowed to 1 m/s so the place can be measured)
/// towards the slab's centre. Returns the core and how far before the slab's near edge
/// (x 2.5) the player's centre was when first hurt (`None`: never hurt in 15 s; the
/// player ends standing on the slab). The project folder lives as long as the
/// returned guard.
fn first_hurt(
    kind: PlayerKind,
    at: Vec3,
    scale: Vec3,
    fix: bool,
) -> (tempfile::TempDir, EditorCore, Option<f32>) {
    let dir = tempfile::tempdir().unwrap();
    let mut core = EditorCore::open(dir.path(), true).unwrap();
    let mut ui = UiState::default();
    let player = make_player(&mut core, &mut ui, kind);
    let id = core.world.find_by_name(player).unwrap();
    core.edit("Slow", |w, _| {
        let mut s = w.get_mut::<ember_runtime::core::Script>(id).unwrap();
        s.fields
            .insert("speed".into(), ember_runtime::core::FieldValue::Float(1.0));
        Ok(())
    })
    .unwrap();
    let lava = make_lava_at(&mut core, &mut ui, at, scale);
    if fix {
        assert!(
            core.trigger_reach_up(lava, crate::core::trigger_check::DEFAULT_REACH)
                .unwrap()
        );
    }
    core.start_play().unwrap();
    core.step(30, DT).unwrap();
    let mut hurt = None;
    for _ in 0..900 {
        walk_towards(&mut core, player, Vec3::new(4.0, 1.0, 1.2));
        if health(&core, player) < 3.0 {
            hurt = Some(LAVA_EDGE_X - position(&mut core, player).x);
            break;
        }
    }
    (dir, core, hurt)
}

fn warned_about_lava(core: &EditorCore) -> Vec<String> {
    core.log
        .entries()
        .filter(|e| e.level == ember_runtime::LogLevel::Warn && e.message.contains("`Lava`"))
        .map(|e| e.message.clone())
        .collect()
}

/// Sam's report: "the thin lava never fires for my ball". It does fire, for the ball and
/// the capsule: a 10 cm slab sticking 9 cm out of the floor hurts the player about a
/// quarter metre before its centre reaches the edge, and a 40 cm slab only a little
/// earlier (its side meets the player's side). Nothing warns about it.
#[test]
fn a_thin_lava_slab_hurts_a_ball_or_capsule_before_it_reaches_the_edge() {
    for kind in [PlayerKind::Capsule, PlayerKind::Ball] {
        let (_dir, core, thin) = first_hurt(kind, LAVA_AT, LAVA_SCALE, false);
        let thin = thin.unwrap_or_else(|| panic!("{kind:?} never hurt by the thin slab"));
        assert!(warned_about_lava(&core).is_empty());
        let (_, _, thick) = first_hurt(
            kind,
            Vec3::new(4.0, 0.2, 0.0),
            Vec3::new(3.0, 0.4, 3.0),
            false,
        );
        let thick = thick.unwrap();
        assert!(
            thin > 0.15,
            "{kind:?}: thin slab hurt {thin} m before its edge"
        );
        assert!(
            thick - thin < 0.3,
            "{kind:?}: thin {thin} m, thick {thick} m before the edge"
        );
    }
}

/// The real way a lava slab never fires: its top level with the floor's (or sunk into
/// it, or less than 2 cm above it). A character controller floats 2 cm above what it
/// stands on, so a walking player crosses the slab without ever touching it. The
/// inspector says so in red with the fix, play start warns, and the fix works.
#[test]
fn a_lava_slab_flush_with_the_floor_never_fires_until_it_reaches_up() {
    // The floor's top is at 1 cm: a 1 cm slab level with it, one sunk 1 cm into it and
    // one 1.5 cm above it (inside the skin).
    for (y, thickness) in [(0.005, 0.01), (-0.01, 0.02), (0.0, 0.05)] {
        let at = Vec3::new(4.0, y, 0.0);
        let scale = Vec3::new(3.0, thickness, 3.0);
        let dir = tempfile::tempdir().unwrap();
        let mut core = EditorCore::open(dir.path(), true).unwrap();
        let mut ui = UiState::default();
        make_player(&mut core, &mut ui, PlayerKind::Capsule);
        let lava = make_lava_at(&mut core, &mut ui, at, scale);
        let (problem, note) = super::trigger_note::note(&core, lava).expect("a note");
        assert!(problem.never_fires() && problem.fixable(), "{problem:?}");
        assert!(
            note.contains("never fires for a character standing on the floor"),
            "{note}"
        );
        drop(core);

        let (_dir, core, hurt) = first_hurt(PlayerKind::Capsule, at, scale, false);
        assert_eq!(hurt, None, "slab at {y}: the capsule was hurt");
        let warnings = warned_about_lava(&core);
        assert!(
            warnings.len() == 1 && warnings[0].contains("never fires"),
            "{warnings:#?}"
        );
        // Made to reach up, it hurts the capsule and the ball.
        for kind in [PlayerKind::Capsule, PlayerKind::Ball] {
            let (_dir, core, hurt) = first_hurt(kind, at, scale, true);
            let hurt = hurt.unwrap_or_else(|| panic!("{kind:?} never hurt after the fix"));
            assert!(hurt > 0.0, "{kind:?} hurt {hurt} m before the edge");
            assert!(warned_about_lava(&core).is_empty());
        }
    }
}

/// The other real way: the player carries no `player` tag (a ball made from a Physics
/// Sphere whose tag was removed, or a hand-written player script). The lava, the coins
/// and the game's `find_tagged("player")` then do nothing, without an error. The editor
/// says so: the inspector and play start name the tag, the script checker warns on the
/// tag literal, and the lava prints a hint the first time the ball rolls over it.
#[test]
fn an_untagged_player_is_named_by_the_checks_and_the_hazard_hints_once() {
    let dir = tempfile::tempdir().unwrap();
    let mut core = EditorCore::open(dir.path(), true).unwrap();
    let mut ui = UiState::default();
    let player = make_player(&mut core, &mut ui, PlayerKind::Ball);
    let ball = core.world.find_by_name(player).unwrap();
    core.edit("Untag", |w, _| {
        w.remove::<Tags>(ball).unwrap();
        Ok(())
    })
    .unwrap();
    let lava = make_lava_at(&mut core, &mut ui, LAVA_AT, LAVA_SCALE);
    let (problem, note) = super::trigger_note::note(&core, lava).expect("a note");
    assert!(problem.never_fires() && !problem.fixable());
    assert!(note.contains("tagged \"player\""), "{note}");
    // The game script's lookup by tag warns.
    let finished = tutorial_scripts().last().unwrap().clone();
    let lints = core.lint_script_source("scripts/game.spk", &finished);
    assert!(
        lints
            .iter()
            .any(|d| d.message.contains("no entity is tagged \"player\"")),
        "{lints:#?}"
    );

    core.start_play().unwrap();
    let warnings = warned_about_lava(&core);
    assert!(
        warnings.len() == 1 && warnings[0].contains("tagged \"player\""),
        "{warnings:#?}"
    );
    // Roll onto the lava and back off, twice: never hurt, one hint.
    for target in [4.0, 0.0, 4.0, 0.0] {
        for _ in 0..240 {
            walk_towards(&mut core, player, Vec3::new(target, 1.0, 1.2));
        }
    }
    assert_eq!(health(&core, player), 3.0);
    // One editor step copies the game's log into the console.
    core.step(1, DT).unwrap();
    let hints: Vec<_> = core
        .log
        .entries()
        .filter(|e| e.message.contains("touched a hazard"))
        .map(|e| e.message.clone())
        .collect();
    assert_eq!(hints.len(), 1, "{hints:#?}");
    assert!(
        hints[0].starts_with("Ball touched a hazard, but nothing is tagged \"player\""),
        "{}",
        hints[0]
    );
}

/// Puts `id` at `at`, keeping the scale its preset gave it.
fn place(core: &mut EditorCore, id: EntityId, at: Vec3) {
    core.edit("Move", |w, _| {
        w.get_mut::<Transform>(id).unwrap().translation = at;
        Ok(())
    })
    .unwrap();
}

/// Creates a Create menu preset and places it, as "set its **Position** to …" in the
/// obby track. The position must be written in the tutorial exactly so.
fn obby_piece(
    core: &mut EditorCore,
    ui: &mut UiState,
    doc: &str,
    preset: &str,
    at: [f32; 3],
) -> EntityId {
    let typed = format!("`{}`, `{}`, `{}`", at[0], at[1], at[2]);
    assert!(
        doc.contains(&typed),
        "the obby track no longer puts a {preset} at {typed}: update this test"
    );
    create_preset(core, ui, preset, None);
    let id = core.selection.primary().unwrap();
    place(core, id, Vec3::from(at));
    id
}

/// Moves an entity of the running game, as a script setting `position` would.
fn teleport(core: &mut EditorCore, name: &str, to: Vec3) {
    let w = game(core);
    let id = w.find_by_name(name).unwrap();
    w.get_mut::<Transform>(id).unwrap().translation = to;
}

fn export_of(core: &EditorCore, name: &str, field: &str) -> Value {
    let sim = &core.play.as_ref().unwrap().sim;
    let id = sim.state.world.find_by_name(name).unwrap();
    sim.state.script_export(id, field).unwrap()
}

/// Steps until the spawn point counted `n` respawns (at most five seconds).
fn until_respawns(core: &mut EditorCore, n: i64) {
    for _ in 0..300 {
        if export_of(core, "Spawn Point", "respawns") == Value::Int(n) {
            return;
        }
        core.step(1, DT).unwrap();
    }
    panic!(
        "still {:?} respawns, wanted {n}",
        export_of(core, "Spawn Point", "respawns")
    );
}

#[test]
fn the_first_obby_is_built_from_gameplay_pieces_and_plays() {
    let dir = tempfile::tempdir().unwrap();
    let mut core = EditorCore::open(dir.path(), true).unwrap();
    let mut ui = UiState::default();
    let doc = std::fs::read_to_string(
        std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../docs/getting-started.md"),
    )
    .unwrap();
    let doc = doc.split_whitespace().collect::<Vec<_>>().join(" ");
    let doc = &doc[doc.find("## Your first obby").unwrap()..];

    // The start: no floor, a spawn pad, the player and its camera.
    for name in ["Floor", "Cube"] {
        let id = core.world.find_by_name(name).unwrap();
        core.delete_entity(id).unwrap();
    }
    obby_piece(&mut core, &mut ui, doc, "Spawn Point", [0.0, 0.0, 0.0]);
    let player = make_player(&mut core, &mut ui, PlayerKind::Capsule);
    let id = core.world.find_by_name(player).unwrap();
    assert!(doc.contains("**Position** to `0`, `1`, `0`, on the pad"));
    place(&mut core, id, Vec3::new(0.0, 1.0, 0.0));
    let camera = core.world.find_by_name("Main Camera").unwrap();
    attach_suggested(&mut core, &mut ui, camera, "Follow camera");

    // The course.
    obby_piece(&mut core, &mut ui, doc, "Platform", [0.0, -0.25, -4.0]);
    obby_piece(&mut core, &mut ui, doc, "Platform", [0.0, 0.75, -9.0]);
    obby_piece(&mut core, &mut ui, doc, "Checkpoint", [0.0, 1.0, -9.0]);
    obby_piece(
        &mut core,
        &mut ui,
        doc,
        "Moving Platform",
        [0.0, 0.75, -17.5],
    );
    obby_piece(&mut core, &mut ui, doc, "Platform", [0.0, 0.75, -21.5]);
    obby_piece(&mut core, &mut ui, doc, "Platform", [0.0, 0.75, -25.5]);
    let kill = obby_piece(&mut core, &mut ui, doc, "Kill Zone", [0.0, 1.15, -23.5]);
    assert!(doc.contains("**Scale** `4`, `0.3`, `0.6`"));
    core.edit("Scale", |w, _| {
        w.get_mut::<Transform>(kill).unwrap().scale = Vec3::new(4.0, 0.3, 0.6);
        Ok(())
    })
    .unwrap();
    // Room to land after the moving platform and to run up to the stripe: the stripe
    // starts at least 3 m into the deck (its near edge is at z = -19.5).
    let near_edge = -23.5 + 0.3;
    assert!(-19.5 - near_edge >= 3.0);
    obby_piece(&mut core, &mut ui, doc, "Goal", [0.0, 1.0, -26.5]);

    // Coins and rules.
    let coins = [
        [0.0, 1.0, -4.0],
        [1.2, 2.0, -9.0],
        [0.0, 2.5, -15.0],
        [-1.2, 2.0, -25.5],
    ];
    for at in coins {
        obby_piece(&mut core, &mut ui, doc, "Coin", at);
    }
    create_preset(&mut core, &mut ui, "Game Rules + HUD", None);
    assert_eq!(
        core.world.name(core.selection.primary().unwrap()),
        "Game Rules"
    );

    // Nothing for the checks to complain about: triggers reach the player, and the only
    // body a script moves is Kinematic.
    assert!(
        core.trigger_problems().is_empty(),
        "{:?}",
        core.trigger_problems()
    );
    assert!(core.static_movers().is_empty());

    core.start_play().unwrap();
    core.step(30, DT).unwrap();
    // The player stands on the pad.
    let at = position(&mut core, player);
    assert!(at.x.abs() < 0.3 && at.z.abs() < 0.3 && at.y > 0.0, "{at}");
    let score = text(&mut core, "Score Text").0;
    assert!(score.contains("Coins 0 / 4"), "{score}");
    // The moving platform moves.
    let platform_start = position(&mut core, "Moving Platform");
    core.step(60, DT).unwrap();
    assert!(
        (position(&mut core, "Moving Platform") - platform_start).length() > 0.5,
        "the moving platform stays put"
    );

    // Falling off brings the player back to the pad.
    teleport(&mut core, player, Vec3::new(10.0, 0.0, 10.0));
    until_respawns(&mut core, 1);
    let at = position(&mut core, player);
    assert!(at.x.abs() < 0.3 && at.z.abs() < 0.3, "back at {at}");

    // After the checkpoint, falling brings it back there…
    teleport(&mut core, player, Vec3::new(0.0, 2.0, -9.0));
    core.step(20, DT).unwrap();
    assert_eq!(export_of(&core, "Checkpoint", "reached"), Value::Bool(true));
    teleport(&mut core, player, Vec3::new(10.0, 0.0, 10.0));
    until_respawns(&mut core, 2);
    let at = position(&mut core, player);
    assert!((at.z + 9.0).abs() < 0.5, "back at {at}");
    // …and so does the kill zone.
    teleport(&mut core, player, Vec3::new(0.0, 1.8, -23.5));
    until_respawns(&mut core, 3);
    let at = position(&mut core, player);
    assert!((at.z + 9.0).abs() < 0.5, "back at {at}");

    // Every coin counts; the goal wins.
    for at in coins {
        // From the left, clear of the goal next to the last coin.
        teleport(&mut core, player, Vec3::from(at) - Vec3::new(0.5, 0.3, 0.0));
        core.step(10, DT).unwrap();
    }
    let score = text(&mut core, "Score Text").0;
    assert!(score.contains("Coins 4 / 4"), "{score}");
    assert_eq!(export_of(&core, "Game Rules", "won"), Value::Bool(false));
    teleport(&mut core, player, Vec3::new(0.0, 2.0, -26.5));
    core.step(20, DT).unwrap();
    assert_eq!(export_of(&core, "Game Rules", "won"), Value::Bool(true));
    let (message, shown) = text(&mut core, "Message Text");
    assert!(shown && message.contains("win"), "{message:?}");
    let errors: Vec<_> = core
        .log
        .entries()
        .filter(|e| e.level == ember_runtime::LogLevel::Error)
        .map(|e| e.message.clone())
        .collect();
    assert!(errors.is_empty(), "{errors:#?}");
}
