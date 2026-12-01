//! Plays Cinderfall Arena (projects/arena), the arena-shooter genre
//! benchmark, headless with simulated keyboard and mouse input, and checks
//! real gameplay outcomes: movement, weapons, enemies, waves, pickups and
//! the game-over/restart loop.

use std::path::PathBuf;
use std::sync::Arc;

use ember_runtime::audio::Audio;
use ember_runtime::core::assets::{AssetSource, FsAssetSource};
use ember_runtime::core::glam::{EulerRot, Vec2, Vec3};
use ember_runtime::core::input::{Key, MouseButton};
use ember_runtime::core::project::ProjectManifest;
use ember_runtime::core::{EntityId, Transform};
use ember_runtime::spark::Value;
use ember_runtime::{LogLevel, ScriptRuntime, Simulation};

const DT: f64 = 1.0 / 60.0;

fn arena_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../projects/arena")
}

/// Starts the arena. With `waves` false the wave director is switched off
/// so a test can stage its own encounter.
fn start(waves: bool) -> Simulation {
    let dir = arena_dir();
    let manifest = ProjectManifest::load(&dir).unwrap();
    let assets: Arc<dyn AssetSource> = Arc::new(FsAssetSource::new(&dir));
    let mut sim = Simulation::from_scene_path(
        &manifest.startup_scene,
        assets,
        Audio::silent(),
        &manifest.simulation,
    )
    .unwrap();
    sim.start();
    if !waves {
        let game = id(&sim, "Game");
        sim.state
            .set_script_export(game, "waves_enabled", Value::Bool(false))
            .unwrap();
    }
    sim
}

fn id(sim: &Simulation, name: &str) -> EntityId {
    sim.state
        .world
        .find_by_name(name)
        .unwrap_or_else(|| panic!("no entity named {name}"))
}

fn field(sim: &Simulation, e: EntityId, name: &str) -> Value {
    sim.state
        .script_export(e, name)
        .unwrap_or_else(|| panic!("entity {e} has no field {name}"))
}

fn float(sim: &Simulation, e: EntityId, name: &str) -> f64 {
    field(sim, e, name).as_float().unwrap()
}

fn int(sim: &Simulation, e: EntityId, name: &str) -> i64 {
    field(sim, e, name).as_int().unwrap()
}

fn boolean(sim: &Simulation, e: EntityId, name: &str) -> bool {
    field(sim, e, name).as_bool().unwrap()
}

fn set(sim: &mut Simulation, e: EntityId, name: &str, v: Value) {
    sim.state.set_script_export(e, name, v).unwrap();
}

fn pos(sim: &Simulation, e: EntityId) -> Vec3 {
    sim.state.world.global_transform(e).translation()
}

fn errors(sim: &Simulation) -> Vec<String> {
    sim.state
        .log
        .entries()
        .filter(|e| e.level == LogLevel::Error)
        .map(|e| format!("[{}] {}", e.source, e.message))
        .collect()
}

fn assert_clean(sim: &Simulation) {
    let errs = errors(sim);
    assert!(errs.is_empty(), "script errors:\n{}", errs.join("\n"));
}

fn step(sim: &mut Simulation, frames: u32) {
    sim.step_frames(frames, DT);
}

fn hold(sim: &mut Simulation, key: Key, frames: u32) {
    sim.state.input.press_key(key);
    step(sim, frames);
    sim.state.input.release_key(key);
    step(sim, 1);
}

fn tap(sim: &mut Simulation, key: Key) {
    hold(sim, key, 1);
}

/// Moves the mouse by `delta` pixels over one frame (mouse-look).
fn look(sim: &mut Simulation, delta: Vec2) {
    sim.state.input.add_mouse_motion(delta);
    step(sim, 1);
}

/// Places the player (teleport) and resets its velocity.
fn place_player(sim: &mut Simulation, at: Vec3, yaw: f64, pitch: f64) {
    let p = id(sim, "Player");
    sim.state
        .world
        .insert(p, Transform::from_translation(at))
        .unwrap();
    sim.state
        .physics
        .set_velocity(&mut sim.state.world, p, Some(Vec3::ZERO), None);
    set(sim, p, "yaw", Value::Float(yaw));
    set(sim, p, "pitch", Value::Float(pitch));
    step(sim, 2);
}

/// Spawns a prefab at `at` the way scripts do (`world.instantiate`).
fn spawn(sim: &mut Simulation, prefab: &str, at: Vec3) -> EntityId {
    let prefab = sim.state.prefab(prefab).unwrap().clone();
    let mut t = prefab
        .entities
        .iter()
        .find(|r| r.id == prefab.root)
        .and_then(|r| r.transform)
        .unwrap_or_default();
    t.translation = at;
    let e = prefab
        .instantiate(&mut sim.state.world, None, Some(t))
        .unwrap();
    step(sim, 1);
    e
}

fn fire(sim: &mut Simulation, frames: u32) {
    sim.state.input.press_mouse(MouseButton::Left);
    step(sim, frames);
    sim.state.input.release_mouse(MouseButton::Left);
    step(sim, 1);
}

#[test]
fn every_arena_script_compiles() {
    let assets = FsAssetSource::new(arena_dir());
    let runtime = ScriptRuntime::new(1_000_000).unwrap();
    let diags = runtime.check_all(&assets);
    assert!(
        diags.is_empty(),
        "{}",
        diags
            .iter()
            .map(|d| d.rendered.clone())
            .collect::<Vec<_>>()
            .join("\n")
    );
}

fn alive(sim: &Simulation, e: EntityId) -> bool {
    sim.state.is_alive(e)
}

fn velocity(sim: &Simulation, e: EntityId) -> Vec3 {
    sim.state.physics.linear_velocity(e).unwrap_or(Vec3::ZERO)
}

fn count_tag(sim: &Simulation, tag: &str) -> usize {
    sim.state
        .world
        .find_by_tag(tag)
        .into_iter()
        .filter(|e| sim.state.is_alive(*e))
        .count()
}

/// Spawns an enemy and freezes it in place (speed 0) so it is an easy target.
fn spawn_dummy(sim: &mut Simulation, prefab: &str, at: Vec3) -> EntityId {
    let e = spawn(sim, prefab, at);
    set(sim, e, "speed", Value::Float(0.0));
    e
}

#[test]
fn smoke_runs_first_wave_without_errors() {
    let mut sim = start(true);
    step(&mut sim, 60 * 8);
    assert_clean(&sim);
    let game = id(&sim, "Game");
    assert_eq!(int(&sim, game, "wave"), 1);
    assert!(int(&sim, game, "spawned") > 0, "wave 1 spawns enemies");
    assert!(count_tag(&sim, "enemy") > 0);
    // The HUD is drawn every frame (crosshair, bars, wave banner...).
    assert!(
        sim.state.ui.len() > 20,
        "HUD commands: {}",
        sim.state.ui.len()
    );
    assert!(sim.state.cursor_locked, "mouse-look locks the cursor");
}

#[test]
fn moving_jumping_and_mouse_look() {
    let mut sim = start(false);
    let p = id(&sim, "Player");
    // A free lane south of the pit (x = 3, z 21 -> 12).
    place_player(&mut sim, Vec3::new(3.0, 1.0, 21.0), 0.0, 0.0);
    step(&mut sim, 30);
    assert!(boolean(&sim, p, "grounded"), "player stands on the floor");
    let start_pos = pos(&sim, p);
    assert!(
        (start_pos.y - 0.9).abs() < 0.1,
        "capsule rests on the floor: {start_pos}"
    );

    // W runs forward (-Z at yaw 0) and reaches the speed cap.
    hold(&mut sim, Key::W, 60);
    let after = pos(&sim, p);
    assert!(
        start_pos.z - after.z > 5.0,
        "moved forward: {start_pos} -> {after}"
    );
    assert!(velocity(&sim, p).length() > 7.0, "near max speed");
    // Ground friction stops the player quickly.
    step(&mut sim, 30);
    assert!(
        velocity(&sim, p).length() < 0.2,
        "friction stops the player"
    );

    // Strafe right.
    let before = pos(&sim, p);
    hold(&mut sim, Key::D, 30);
    assert!(pos(&sim, p).x - before.x > 1.5, "strafed right");

    // Jump: rises about 1.5 m and lands again.
    step(&mut sim, 30);
    let ground_y = pos(&sim, p).y;
    sim.state.input.press_key(Key::Space);
    step(&mut sim, 2);
    sim.state.input.release_key(Key::Space);
    let mut apex = ground_y;
    for _ in 0..60 {
        step(&mut sim, 1);
        apex = apex.max(pos(&sim, p).y);
    }
    let height = apex - ground_y;
    assert!(height > 1.2 && height < 2.0, "jump height {height}");
    assert!((pos(&sim, p).y - ground_y).abs() < 0.05, "landed");
    assert!(boolean(&sim, p, "grounded"));
    assert_eq!(int(&sim, p, "jumps"), 1);

    // Mouse-look: yaw turns the body, so W now moves along the new heading.
    look(&mut sim, Vec2::new(-200.0, 0.0));
    let yaw = float(&sim, p, "yaw");
    assert!((yaw - 0.48).abs() < 1e-6, "yaw {yaw}");
    let (rot_y, _, _) = sim
        .state
        .world
        .get::<Transform>(p)
        .unwrap()
        .rotation
        .to_euler(EulerRot::YXZ);
    assert!(
        (f64::from(rot_y) - yaw).abs() < 1e-3,
        "body yaw follows the mouse"
    );
    let before = pos(&sim, p);
    hold(&mut sim, Key::W, 30);
    let moved = pos(&sim, p) - before;
    assert!(
        moved.x < -1.0 && moved.z < -1.0,
        "moved along the turned heading: {moved}"
    );

    // Pitch is clamped (no flipping over).
    look(&mut sim, Vec2::new(0.0, 100_000.0));
    assert!((float(&sim, p, "pitch") + 1.53).abs() < 1e-6);
    assert_clean(&sim);
}

/// On a 144 Hz display the body only moves on the 60 Hz physics steps; the
/// camera is extrapolated with `time.fixed_alpha()` so it still advances
/// evenly every rendered frame instead of stuttering.
#[test]
fn camera_glides_between_physics_steps_on_fast_displays() {
    let mut sim = start(false);
    let head = id(&sim, "Head");
    place_player(&mut sim, Vec3::new(3.0, 1.0, 21.0), 0.0, 0.0);
    sim.state.input.press_key(Key::W);
    sim.step_frames(90, 1.0 / 144.0);
    let mut last = pos(&sim, head);
    let mut steps = Vec::new();
    for _ in 0..30 {
        sim.step_frames(1, 1.0 / 144.0);
        let now = pos(&sim, head);
        steps.push(last.z - now.z);
        last = now;
    }
    sim.state.input.release_key(Key::W);
    let min = steps.iter().copied().fold(f32::MAX, f32::min);
    let max = steps.iter().copied().fold(0.0, f32::max);
    let even = 8.5 / 144.0;
    assert!(
        min > even * 0.6 && max < even * 1.4,
        "camera moves {min}..{max} m per frame, expected about {even}"
    );
    assert_clean(&sim);
}

#[test]
fn air_control_preserves_momentum_for_strafe_jumping() {
    let mut sim = start(false);
    let p = id(&sim, "Player");
    // The open top of the north balcony (x -22..22, z -30..-22, y 4).
    place_player(
        &mut sim,
        Vec3::new(-21.0, 5.0, -23.0),
        -std::f64::consts::FRAC_PI_2,
        0.0,
    );
    step(&mut sim, 20);
    // Run east (yaw -90 degrees looks along +X), then bunny-hop while
    // strafing left and turning the mouse left: speed builds beyond the
    // ground cap.
    sim.state.input.press_key(Key::W);
    step(&mut sim, 30);
    sim.state.input.release_key(Key::W);
    sim.state.input.press_key(Key::Space);
    sim.state.input.press_key(Key::A);
    let mut h: f32 = 0.0;
    for _ in 0..36 {
        sim.state.input.add_mouse_motion(Vec2::new(-4.0, 0.0));
        step(&mut sim, 1);
        let v = velocity(&sim, p);
        h = h.max(Vec3::new(v.x, 0.0, v.z).length());
    }
    sim.state.input.release_key(Key::Space);
    sim.state.input.release_key(Key::A);
    assert!(
        h > 8.6,
        "strafe jumping gains speed past the 8.5 m/s cap: {h}"
    );
    assert!(int(&sim, p, "jumps") >= 1);
    assert_clean(&sim);
}

#[test]
fn rifle_hitscan_kills_an_enemy_in_view() {
    let mut sim = start(false);
    let game = id(&sim, "Game");
    let p = id(&sim, "Player");
    place_player(&mut sim, Vec3::new(3.0, 1.0, 18.0), 0.0, -0.08);
    let husk = spawn_dummy(
        &mut sim,
        "prefabs/husk.prefab.ron",
        Vec3::new(3.0, 1.0, 10.0),
    );
    let ammo = int(&sim, p, "ammo_rifle");
    let mut saw_tracer = false;
    sim.state.input.press_mouse(MouseButton::Left);
    for _ in 0..90 {
        step(&mut sim, 1);
        saw_tracer |= count_tag(&sim, "fx") > 0;
        if !alive(&sim, husk) {
            break;
        }
    }
    sim.state.input.release_mouse(MouseButton::Left);
    assert!(!alive(&sim, husk), "the husk died");
    assert!(saw_tracer, "tracers and impact sparks were spawned");
    assert_eq!(int(&sim, game, "kills"), 1);
    assert_eq!(int(&sim, game, "score"), 100);
    let fired = ammo - int(&sim, p, "ammo_rifle");
    assert!(
        (5..=9).contains(&fired),
        "60 hp at 11 per hit: fired {fired}"
    );
    assert_eq!(int(&sim, p, "hits"), fired, "every shot hit");
    assert!(float(&sim, p, "kill_marker") > 0.0, "kill hit-marker");
    assert_clean(&sim);
}

#[test]
fn weapon_switching_by_keys_wheel_and_last_weapon() {
    let mut sim = start(false);
    let p = id(&sim, "Player");
    assert_eq!(int(&sim, p, "weapon"), 0);
    tap(&mut sim, Key::Digit2);
    assert_eq!(int(&sim, p, "weapon"), 1);
    tap(&mut sim, Key::Digit3);
    assert_eq!(int(&sim, p, "weapon"), 2);
    tap(&mut sim, Key::Q);
    assert_eq!(int(&sim, p, "weapon"), 1, "Q returns to the last weapon");
    sim.state.input.add_scroll(Vec2::new(0.0, -1.0));
    step(&mut sim, 1);
    assert_eq!(int(&sim, p, "weapon"), 2, "wheel down cycles forward");
    sim.state.input.add_scroll(Vec2::new(0.0, 1.0));
    step(&mut sim, 1);
    assert_eq!(int(&sim, p, "weapon"), 1, "wheel up cycles back");

    // The scattergun fires one shell per shot, after the raise delay.
    step(&mut sim, 20);
    let shells = int(&sim, p, "ammo_shells");
    fire(&mut sim, 2);
    assert_eq!(int(&sim, p, "ammo_shells"), shells - 1);
    // Out of ammo: clicking does nothing but click.
    set(&mut sim, p, "ammo_shells", Value::Int(0));
    step(&mut sim, 60);
    fire(&mut sim, 2);
    assert_eq!(int(&sim, p, "ammo_shells"), 0);
    assert_clean(&sim);
}

#[test]
fn rocket_splash_pushes_bodies_and_damages_enemies() {
    let mut sim = start(false);
    let p = id(&sim, "Player");
    // Aim at the floor ~6 m ahead.
    place_player(&mut sim, Vec3::new(3.0, 1.0, 20.0), 0.0, -0.25);
    tap(&mut sim, Key::Digit3);
    step(&mut sim, 20);
    let target = Vec3::new(3.0, 0.0, 20.0 - 1.52 / 0.25f32.tan());
    let crate_ = spawn(
        &mut sim,
        "prefabs/crate.prefab.ron",
        target + Vec3::new(1.4, 0.5, 0.0),
    );
    let brute = spawn_dummy(
        &mut sim,
        "prefabs/brute.prefab.ron",
        target + Vec3::new(-1.8, 1.4, 0.0),
    );
    step(&mut sim, 30);
    let crate_start = pos(&sim, crate_);
    let rockets = int(&sim, p, "ammo_rockets");
    fire(&mut sim, 1);
    assert_eq!(int(&sim, p, "ammo_rockets"), rockets - 1);
    let mut saw_rocket = false;
    let mut saw_explosion = false;
    let mut crate_speed: f32 = 0.0;
    for _ in 0..60 {
        step(&mut sim, 1);
        saw_rocket |= count_tag(&sim, "projectile") > 0;
        saw_explosion |= sim.state.world.find_by_name("Explosion").is_some();
        crate_speed = crate_speed.max(velocity(&sim, crate_).length());
    }
    assert!(saw_rocket && saw_explosion, "rocket flew and exploded");
    // The blast leaves alpha-blended smoke that fades out over time.
    let smoke: Vec<EntityId> = sim
        .state
        .world
        .entities()
        .into_iter()
        .filter(|e| sim.state.world.name(*e) == "Smoke")
        .collect();
    assert!(
        smoke.len() >= 6,
        "explosion left smoke ({} puffs)",
        smoke.len()
    );
    let alpha_of = |sim: &Simulation, e: EntityId| {
        let mr = sim
            .state
            .world
            .get::<ember_runtime::core::MeshRenderer>(e)
            .unwrap();
        assert_eq!(
            mr.material.alpha_mode,
            ember_runtime::core::AlphaMode::Blend
        );
        mr.material.base_color.w
    };
    let a0 = alpha_of(&sim, smoke[0]);
    step(&mut sim, 30);
    if sim.state.world.contains(smoke[0]) {
        assert!(alpha_of(&sim, smoke[0]) < a0, "smoke fades");
    }
    step(&mut sim, 180);
    assert!(
        smoke.iter().all(|e| !sim.state.world.contains(*e)),
        "smoke puffs are cleaned up"
    );
    assert!(
        crate_speed > 3.0,
        "the blast threw the crate (peak speed {crate_speed})"
    );
    assert!(pos(&sim, crate_).distance(crate_start) > 0.5, "crate moved");
    let hp = float(&sim, brute, "hp");
    assert!(
        hp < 260.0 - 30.0 && hp > 0.0,
        "splash damaged the brute: {hp}"
    );
    // The player was outside the blast radius.
    assert_eq!(float(&sim, p, "health"), 100.0);
    assert_clean(&sim);
}

#[test]
fn rocket_jump_launches_high_and_costs_health() {
    let mut sim = start(false);
    let p = id(&sim, "Player");
    place_player(&mut sim, Vec3::new(3.0, 1.0, 15.0), 0.0, 0.0);
    step(&mut sim, 20);
    let ground = pos(&sim, p).y;

    // Plain jump for reference.
    sim.state.input.press_key(Key::Space);
    step(&mut sim, 1);
    sim.state.input.release_key(Key::Space);
    let mut plain: f32 = 0.0;
    for _ in 0..70 {
        step(&mut sim, 1);
        plain = plain.max(pos(&sim, p).y - ground);
    }

    // Look straight down, jump and fire at the same time.
    tap(&mut sim, Key::Digit3);
    step(&mut sim, 30);
    set(&mut sim, p, "pitch", Value::Float(-1.53));
    sim.state.input.press_key(Key::Space);
    sim.state.input.press_mouse(MouseButton::Left);
    step(&mut sim, 1);
    sim.state.input.release_key(Key::Space);
    sim.state.input.release_mouse(MouseButton::Left);
    let mut rocket: f32 = 0.0;
    for _ in 0..120 {
        step(&mut sim, 1);
        rocket = rocket.max(pos(&sim, p).y - ground);
    }
    assert!(
        rocket > plain * 2.5,
        "rocket jump {rocket} m vs jump {plain} m"
    );
    let health = float(&sim, p, "health");
    assert!(
        health < 90.0 && health > 50.0,
        "self damage is reduced: {health}"
    );
    assert_clean(&sim);
}

#[test]
fn barrels_explode_when_shot() {
    let mut sim = start(false);
    let p = id(&sim, "Player");
    let barrels_before = count_tag(&sim, "barrel");
    // The barrel at (10, 0.6, -8): stand south of it and shoot it.
    place_player(&mut sim, Vec3::new(10.0, 1.0, -1.0), 0.0, -0.12);
    sim.state.input.press_mouse(MouseButton::Left);
    step(&mut sim, 60);
    sim.state.input.release_mouse(MouseButton::Left);
    step(&mut sim, 30);
    assert_eq!(
        count_tag(&sim, "barrel"),
        barrels_before - 1,
        "barrel exploded"
    );
    assert_eq!(
        float(&sim, p, "health"),
        100.0,
        "7 m away is outside the blast"
    );
    assert_clean(&sim);
}

#[test]
fn rusher_chases_around_cover_and_hits_the_player() {
    let mut sim = start(false);
    let p = id(&sim, "Player");
    // Player behind the cover wall at (8, z = 17); the husk starts on the
    // other side of it.
    place_player(&mut sim, Vec3::new(8.0, 1.0, 19.5), 0.0, 0.0);
    let husk = spawn(
        &mut sim,
        "prefabs/husk.prefab.ron",
        Vec3::new(8.0, 1.0, 13.0),
    );
    let mut closest = f32::MAX;
    for _ in 0..360 {
        step(&mut sim, 1);
        closest = closest.min(pos(&sim, husk).distance(pos(&sim, p)));
        if float(&sim, p, "health") < 100.0 {
            break;
        }
    }
    assert!(
        closest < 2.5,
        "the husk got around the cover (closest {closest})"
    );
    assert!(float(&sim, p, "health") < 100.0, "and hit the player");
    assert!(int(&sim, husk, "attacks") >= 1);
    assert_clean(&sim);
}

#[test]
fn rusher_does_not_walk_into_the_lava() {
    let mut sim = start(false);
    let p = id(&sim, "Player");
    // Player on the far side of the pit; the direct path crosses lava.
    place_player(&mut sim, Vec3::new(3.5, 1.0, -9.0), 0.0, 0.0);
    set(&mut sim, p, "god", Value::Bool(true));
    let husk = spawn(
        &mut sim,
        "prefabs/husk.prefab.ron",
        Vec3::new(3.5, 1.0, 9.0),
    );
    let hazard = id(&sim, "Lava Hazard");
    let mut lowest = f32::MAX;
    for _ in 0..600 {
        step(&mut sim, 1);
        if !alive(&sim, husk) {
            break;
        }
        lowest = lowest.min(pos(&sim, husk).y);
        assert_eq!(int(&sim, hazard, "inside_count"), 0, "nobody in the lava");
    }
    assert!(alive(&sim, husk), "the husk survived");
    assert!(
        lowest > 0.3,
        "it never dropped into the pit (lowest y {lowest})"
    );
    assert!(
        pos(&sim, husk).distance(pos(&sim, p)) < 3.0,
        "it reached the player around the pit"
    );
    assert_clean(&sim);
}

#[test]
fn drone_keeps_distance_fires_and_bolts_can_be_dodged() {
    fn damage_from_drone(dodge: bool) -> (f64, i64) {
        let mut sim = start(false);
        let p = id(&sim, "Player");
        place_player(&mut sim, Vec3::new(0.0, 1.0, 20.0), 0.0, 0.0);
        let drone = spawn(
            &mut sim,
            "prefabs/wisp.prefab.ron",
            Vec3::new(0.0, 5.0, 8.0),
        );
        for i in 0..600 {
            if dodge {
                // Alternate strafing directions every 0.75 s.
                let left = (i / 45) % 2 == 0;
                sim.state
                    .input
                    .release_key(if left { Key::D } else { Key::A });
                sim.state
                    .input
                    .press_key(if left { Key::A } else { Key::D });
            }
            step(&mut sim, 1);
        }
        assert_clean(&sim);
        let d = pos(&sim, drone).distance(pos(&sim, p));
        assert!((5.0..25.0).contains(&d), "drone keeps its distance: {d}");
        (float(&sim, p, "damage_taken"), int(&sim, drone, "shots"))
    }
    let (standing, shots) = damage_from_drone(false);
    assert!(shots >= 3, "the drone fired {shots} bolts");
    assert!(standing >= 20.0, "bolts hit a standing player: {standing}");
    let (dodging, _) = damage_from_drone(true);
    assert!(
        dodging < standing,
        "strafing dodges bolts ({dodging} vs {standing})"
    );
}

#[test]
fn waves_advance_when_cleared() {
    let mut sim = start(true);
    let game = id(&sim, "Game");
    let p = id(&sim, "Player");
    set(&mut sim, p, "god", Value::Bool(true));
    step(&mut sim, 60 * 4);
    assert_eq!(int(&sim, game, "wave"), 1);
    assert_eq!(int(&sim, game, "state"), 1, "wave in progress");
    let mut frames = 0;
    // Smite everything that spawns until the wave is cleared.
    while int(&sim, game, "state") == 1 {
        for e in sim.state.world.find_by_tag("enemy") {
            if sim.state.is_alive(e) {
                let _ = sim
                    .state
                    .set_script_export(e, "pending_damage", Value::Float(9999.0));
            }
        }
        step(&mut sim, 1);
        frames += 1;
        assert!(frames < 60 * 60, "wave 1 never ended");
    }
    let kills = int(&sim, game, "kills");
    assert_eq!(
        kills,
        int(&sim, game, "spawned"),
        "every spawned enemy died"
    );
    assert!(kills >= 5);
    assert_eq!(int(&sim, game, "state"), 2, "intermission");
    assert!(int(&sim, game, "score") >= 250, "wave bonus");
    step(&mut sim, 60 * 6);
    assert_eq!(int(&sim, game, "wave"), 2, "next wave started");
    assert_eq!(int(&sim, game, "state"), 1);
    assert_clean(&sim);
}

#[test]
fn pickups_heal_arm_and_resupply_then_respawn() {
    let mut sim = start(false);
    let p = id(&sim, "Player");
    set(&mut sim, p, "health", Value::Float(50.0));
    place_player(&mut sim, Vec3::new(0.0, 1.0, -19.0), 0.0, 0.0);
    step(&mut sim, 5);
    assert_eq!(float(&sim, p, "health"), 75.0, "+25 health");
    let pickup = sim
        .state
        .world
        .find_by_tag("pickup")
        .into_iter()
        .find(|e| {
            let q = pos(&sim, *e);
            q.x.abs() < 0.1 && (q.z + 19.0).abs() < 0.1
        })
        .unwrap();
    assert!(!boolean(&sim, pickup, "active"), "taken");
    // Standing on it again does nothing until it respawns (20 s).
    set(&mut sim, p, "health", Value::Float(40.0));
    step(&mut sim, 60);
    assert_eq!(float(&sim, p, "health"), 40.0);
    step(&mut sim, 60 * 20);
    assert_eq!(
        float(&sim, p, "health"),
        65.0,
        "respawned and picked up again while standing on it"
    );

    // Ammo crate refills cells and shells.
    set(&mut sim, p, "ammo_rifle", Value::Int(0));
    place_player(&mut sim, Vec3::new(9.0, 1.0, 9.0), 0.0, 0.0);
    step(&mut sim, 5);
    assert_eq!(int(&sim, p, "ammo_rifle"), 60);

    // Armor on the north balcony.
    place_player(&mut sim, Vec3::new(0.0, 5.0, -27.0), 0.0, 0.0);
    step(&mut sim, 30);
    assert_eq!(float(&sim, p, "armor"), 50.0);
    assert_clean(&sim);
}

#[test]
fn armor_absorbs_damage() {
    let mut sim = start(false);
    let p = id(&sim, "Player");
    set(&mut sim, p, "armor", Value::Float(50.0));
    set(&mut sim, p, "pending_damage", Value::Float(30.0));
    step(&mut sim, 1);
    let health = float(&sim, p, "health");
    let armor = float(&sim, p, "armor");
    assert!(
        (armor - (50.0 - 19.8)).abs() < 1e-6,
        "armor took 66%: {armor}"
    );
    assert!(
        (health - (100.0 - 10.2)).abs() < 1e-6,
        "health took the rest: {health}"
    );
}

#[test]
fn jump_pad_launches_onto_the_tower() {
    let mut sim = start(false);
    let p = id(&sim, "Player");
    place_player(
        &mut sim,
        Vec3::new(19.5, 1.0, 0.0),
        -std::f64::consts::FRAC_PI_2,
        0.0,
    );
    let mut peak = 0.0f32;
    for _ in 0..120 {
        step(&mut sim, 1);
        peak = peak.max(velocity(&sim, p).y);
    }
    assert!(peak > 10.0, "launched upwards ({peak} m/s)");
    let at = pos(&sim, p);
    assert!(at.x > 23.0 && at.y > 3.0, "landed on the east tower: {at}");
    assert!(boolean(&sim, p, "grounded"));
    assert_eq!(int(&sim, id(&sim, "Pad East"), "launches"), 1);
    assert_clean(&sim);
}

#[test]
fn lava_burns() {
    let mut sim = start(false);
    let p = id(&sim, "Player");
    place_player(&mut sim, Vec3::new(3.0, 0.0, 3.0), 0.0, 0.0);
    step(&mut sim, 60);
    let health = float(&sim, p, "health");
    assert!(health < 80.0 && health > 40.0, "lava burns ~35/s: {health}");
    assert_clean(&sim);
}

#[test]
fn death_shows_game_over_and_r_restarts() {
    let mut sim = start(true);
    let game = id(&sim, "Game");
    let p = id(&sim, "Player");
    step(&mut sim, 60 * 5);
    set(&mut sim, game, "score", Value::Int(1234));
    set(&mut sim, p, "pending_damage", Value::Float(500.0));
    step(&mut sim, 2);
    assert!(boolean(&sim, p, "dead"));
    assert!(boolean(&sim, game, "game_over"));
    assert!(!sim.state.cursor_locked, "cursor released on death");
    // R is ignored for a moment so a held key does not skip the screen.
    step(&mut sim, 60);
    tap(&mut sim, Key::R);
    step(&mut sim, 2);
    let game = id(&sim, "Game");
    let p = id(&sim, "Player");
    assert!(!boolean(&sim, game, "game_over"), "restarted");
    assert_eq!(int(&sim, game, "score"), 0);
    assert_eq!(int(&sim, game, "wave"), 0);
    assert_eq!(float(&sim, p, "health"), 100.0);
    assert!(!boolean(&sim, p, "dead"));
    assert_eq!(
        count_tag(&sim, "enemy"),
        0,
        "enemies of the old run are gone"
    );
    assert_clean(&sim);
}

#[test]
fn escape_pauses_the_game() {
    let mut sim = start(false);
    let game = id(&sim, "Game");
    let p = id(&sim, "Player");
    step(&mut sim, 10);
    tap(&mut sim, Key::Escape);
    assert!(boolean(&sim, game, "paused"));
    let before = pos(&sim, p);
    hold(&mut sim, Key::W, 30);
    assert!(
        pos(&sim, p).distance(before) < 0.01,
        "no movement while paused"
    );
    tap(&mut sim, Key::Escape);
    assert!(!boolean(&sim, game, "paused"));
    hold(&mut sim, Key::W, 30);
    assert!(pos(&sim, p).distance(before) > 1.0);
    assert_clean(&sim);
}

/// An aim-bot plays the real game: it turns towards the nearest visible
/// enemy with mouse motion, fires the rifle and backs away from melee range.
/// Returns (waves cleared, kills, died).
fn bot_play(sim: &mut Simulation, seconds: u32) -> (i64, i64, bool) {
    let p = id(sim, "Player");
    let game = id(sim, "Game");
    for _ in 0..seconds * 60 {
        if boolean(sim, p, "dead") {
            break;
        }
        // Out of cells: scattergun, then the launcher.
        let weapon = int(sim, p, "weapon");
        let ammo = [
            int(sim, p, "ammo_rifle"),
            int(sim, p, "ammo_shells"),
            int(sim, p, "ammo_rockets"),
        ];
        for key in [Key::Digit1, Key::Digit2, Key::Digit3] {
            sim.state.input.release_key(key);
        }
        if ammo[weapon as usize] == 0
            && let Some(w) = (0..3).find(|w| ammo[*w] > 0)
        {
            sim.state
                .input
                .press_key([Key::Digit1, Key::Digit2, Key::Digit3][w]);
        }
        let mut aligned = false;
        let eye = pos(sim, id(sim, "Head"));
        let me = pos(sim, p);
        let target = sim
            .state
            .world
            .find_by_tag("enemy")
            .into_iter()
            .filter(|e| sim.state.is_alive(*e))
            .map(|e| pos(sim, e))
            .min_by(|a, b| a.distance(me).total_cmp(&b.distance(me)));
        let mut back = false;
        if let Some(t) = target {
            let d = t - eye;
            let want_yaw = f64::from((-d.x).atan2(-d.z));
            let flat = (d.x * d.x + d.z * d.z).sqrt();
            let want_pitch = f64::from(d.y.atan2(flat));
            let yaw = float(sim, p, "yaw");
            let pitch = float(sim, p, "pitch");
            let mut dyaw = want_yaw - yaw;
            while dyaw > std::f64::consts::PI {
                dyaw -= std::f64::consts::TAU;
            }
            while dyaw < -std::f64::consts::PI {
                dyaw += std::f64::consts::TAU;
            }
            // Mouse pixels (sensitivity 0.0024 rad/px), at most 40 px per frame.
            let sens = float(sim, p, "sensitivity");
            let dx = (-dyaw / sens).clamp(-40.0, 40.0) as f32;
            let dy = (-(want_pitch - pitch) / sens).clamp(-40.0, 40.0) as f32;
            sim.state.input.add_mouse_motion(Vec2::new(dx, dy));
            back = flat < 4.0;
            aligned = dyaw.abs() < 0.08 && (want_pitch - pitch).abs() < 0.08;
        }
        if aligned {
            sim.state.input.press_mouse(MouseButton::Left);
        } else {
            sim.state.input.release_mouse(MouseButton::Left);
        }
        if back {
            sim.state.input.press_key(Key::S);
        } else {
            sim.state.input.release_key(Key::S);
        }
        step(sim, 1);
    }
    sim.state.input.release_mouse(MouseButton::Left);
    sim.state.input.release_key(Key::S);
    let wave = int(sim, game, "wave");
    let cleared = if int(sim, game, "state") == 2 {
        wave
    } else {
        wave - 1
    };
    (cleared, int(sim, game, "kills"), boolean(sim, p, "dead"))
}

#[test]
fn aim_bot_clears_the_first_wave() {
    let mut sim = start(true);
    let p = id(&sim, "Player");
    set(&mut sim, p, "infinite_ammo", Value::Bool(true));
    let (cleared, kills, died) = bot_play(&mut sim, 45);
    eprintln!("bot: cleared {cleared} waves, {kills} kills, died {died}");
    assert!(
        cleared >= 1,
        "the bot clears wave 1 ({kills} kills, died {died})"
    );
    assert!(kills >= 5);
    assert_clean(&sim);
}

/// Soak test and difficulty probe: the aim-bot plays for five minutes of
/// game time (or until it dies) with pickups and all weapons' ammo rules.
#[test]
#[ignore]
fn bot_marathon() {
    let mut sim = start(true);
    let t = std::time::Instant::now();
    let (cleared, kills, died) = bot_play(&mut sim, 300);
    let frames = sim.state.time.frame;
    eprintln!(
        "marathon: cleared {cleared} waves, {kills} kills, died {died}, {frames} frames, avg {:.3} ms/frame",
        t.elapsed().as_secs_f64() * 1000.0 / frames as f64
    );
    assert_clean(&sim);
}

/// Heavy load: a late wave's worth of enemies plus continuous fire.
/// Run with `cargo test --release -p ember-runtime --test arena -- --ignored --nocapture`.
#[test]
#[ignore]
fn perf_heavy_wave() {
    let mut sim = start(false);
    let p = id(&sim, "Player");
    set(&mut sim, p, "god", Value::Bool(true));
    set(&mut sim, p, "infinite_ammo", Value::Bool(true));
    place_player(&mut sim, Vec3::new(0.0, 1.0, 22.0), 0.0, -0.05);
    for i in 0..40 {
        let a = i as f32 * 0.7;
        let r = 14.0 + (i % 5) as f32 * 2.5;
        let x = (a.cos() * r).clamp(-27.0, 27.0);
        let z = (-a.sin().abs() * r * 0.9 - 2.0).clamp(-27.0, 27.0);
        let prefab = if i % 8 == 0 {
            "prefabs/brute.prefab.ron"
        } else {
            "prefabs/husk.prefab.ron"
        };
        spawn(&mut sim, prefab, Vec3::new(x, 1.2, z));
    }
    for i in 0..20 {
        let x = -20.0 + i as f32 * 2.0;
        spawn(
            &mut sim,
            "prefabs/wisp.prefab.ron",
            Vec3::new(x, 7.0 + (i % 3) as f32, -14.0),
        );
    }
    // Keep enemies alive so the load stays constant.
    for e in sim.state.world.find_by_tag("enemy") {
        let _ = sim.state.set_script_export(e, "hp", Value::Float(1.0e9));
    }
    step(&mut sim, 30);
    let frames = 600;
    let mut worst = 0.0f64;
    let mut max_entities = 0;
    sim.state.input.press_mouse(MouseButton::Left);
    let start_time = std::time::Instant::now();
    for i in 0..frames {
        if i % 120 == 0 {
            // Alternate rifle and launcher to mix hitscan and explosions.
            sim.state.input.press_key(if (i / 120) % 2 == 0 {
                Key::Digit1
            } else {
                Key::Digit3
            });
        }
        let dx = if (i / 60) % 2 == 0 { 6.0 } else { -6.0 };
        sim.state.input.add_mouse_motion(Vec2::new(dx, 0.0));
        let t = std::time::Instant::now();
        step(&mut sim, 1);
        worst = worst.max(t.elapsed().as_secs_f64());
        sim.state.input.release_key(Key::Digit1);
        sim.state.input.release_key(Key::Digit3);
        max_entities = max_entities.max(sim.state.world.len());
    }
    let total = start_time.elapsed().as_secs_f64();
    sim.state.input.release_mouse(MouseButton::Left);
    eprintln!(
        "arena perf: {frames} frames, avg {:.3} ms/frame, worst {:.3} ms, peak {} entities, {} bodies, {} enemies",
        total * 1000.0 / frames as f64,
        worst * 1000.0,
        max_entities,
        sim.state.physics.body_count(),
        count_tag(&sim, "enemy"),
    );
    assert_clean(&sim);
}
