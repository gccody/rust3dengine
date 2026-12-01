<img src="assets/icon.svg" width="64" height="64" alt="">

# Ember

Ember is a 3D game engine written in Rust, with its own scripting language,
**Spark**. It runs on Windows, macOS and Linux. It ships with an editor, a
standalone player and an exporter, and every editor feature can be driven
over a JSON-RPC API, so AI agents and scripts can build and test games
without a human at the keyboard.

| | |
|---|---|
| **Rendering** | wgpu (Vulkan / Metal / DX12): PBR metallic-roughness, image-based lighting from HDRIs, cascaded shadow maps with PCF, SSAO, HDR pipeline with bloom and ACES/AgX tonemapping, glTF/GLB import |
| **Physics** | rapier3d rigid bodies (dynamic, fixed, kinematic), box/sphere/capsule/cylinder colliders, sensors, collision events, ray casts and overlap queries; deterministic |
| **Audio** | kira playback with spatial voices that follow entities |
| **Scripting** | Spark: a statically typed language compiled to a register bytecode VM, with `vec2`/`vec3`/`quat`/`entity` as first-class types, lifecycle hooks, reference counting instead of a GC, and hot reload that keeps scene state |
| **ECS** | Archetype ECS (hecs) with stable entity ids, RON scenes and prefabs, subtree activation (inactive entities are not drawn, simulated or scripted) |
| **Input** | Keyboard, mouse and hot-pluggable gamepads (gilrs, rumble); rebindable input actions from `input.ron` with radial/axial deadzones and 2D composites; typed text for name entry; exact press/release edges in both `on_update` and `on_fixed_update` |
| **Saves** | Typed save slots and player preferences in the per-user data directory: atomic writes, checksummed versioned format, validated slot names; in-memory while playing in the editor |
| **Editor** | egui: hierarchy, inspector, transform gizmos, play/pause/step, console, asset browser, script editor with live diagnostics, undo/redo |
| **Automation** | Localhost JSON-RPC server (63 methods, including simulated gamepads and typed text), `ember-ctl` CLI client, headless mode |
| **Shipping** | `ember-editor export` produces a standalone executable and a checksummed `.pak` asset bundle; the player writes rotating log files and crash reports to the per-user data directory, recovers from lost surfaces and GPU devices, scales HUDs on HiDPI displays, lets games switch fullscreen/resolution/vsync at runtime, and runs without a console window on Windows; every file the engine saves is written atomically |

## Quick start

```sh
# Requirements: Rust (stable), a Vulkan/Metal/DX12 GPU.
# Linux packages: pkg-config libasound2-dev libudev-dev libxkbcommon-dev libwayland-dev libdbus-1-dev
cargo build --release

# Open the feature showcase / test scene in the editor
cargo run --release -p ember-editor -- --project projects/sandbox

# New project
cargo run --release -p ember-editor -- new games/my_game --name "My Game"
cargo run --release -p ember-editor -- --project games/my_game

# Run a project without the editor
cargo run --release -p ember-runtime --bin ember-player -- --project projects/sandbox

# Export a standalone game
cargo run --release -p ember-editor -- export --project projects/sandbox --out dist/sandbox
./dist/sandbox/ember-sandbox
```

No environment setup is needed: when the editor or player is started from
a terminal that did not inherit the desktop session (IDE terminals, SSH,
launchers), they find the user's running Wayland or X11 session themselves.
Use `--headless` to run the editor without a window.

Editor controls: right-drag to orbit (hold it and use WASD/QE to fly),
middle-drag to pan, scroll to zoom, F to frame the selection, W/E/R to switch
gizmo modes, Ctrl to snap, Ctrl+Z/Y to undo/redo, Ctrl+S to save, Ctrl+D to
duplicate, Del to delete. While playing, click the viewport to send input to
the game and press Shift+Esc to release it.

## A Spark script

```spark
export var speed: float = 6.0
export var jump: float = 5.0

fn on_fixed_update(dt: float) {
    let dir = vec3(input.axis("A", "D"), 0, input.axis("W", "S"))
    if dir.length() > 0.0 {
        self.apply_force(dir.normalized() * speed * 4.0)
    }
}

fn on_update(dt: float) {
    let grounded = physics.raycast_from(self, self.world_position, vec3(0, -1, 0), 1.1)
    if grounded and input.key_pressed("Space") {
        self.apply_impulse(vec3(0, jump, 0))
    }
}

fn on_collision(other: entity) {
    if other.has_tag("coin") {
        world.destroy(other)
        audio.play("assets/audio/coin.wav")
    }
}
```

## Driving the editor from tools or AI agents

```sh
ember-editor --project games/my_game --headless &
ember-ctl -p games/my_game entity.create '{"name": "Ball", "components": {"mesh_renderer": {"mesh": {"Primitive": "Sphere"}}}}'
ember-ctl -p games/my_game script.write '{"path": "scripts/ball.spk"}' --file source=ball.spk
ember-ctl -p games/my_game play.start
ember-ctl -p games/my_game play.step '{"frames": 120}'
ember-ctl -p games/my_game render.screenshot '{"path": "/tmp/frame.png"}'
```

See [docs/rpc.md](docs/rpc.md) for every method.

## Documentation

* [docs/architecture.md](docs/architecture.md): crates, data flow, determinism
* [docs/scripting-api.md](docs/scripting-api.md): the engine API available to Spark
* [docs/spark/spec.md](docs/spark/spec.md): the Spark language reference and grammar
* [docs/spark/abi.md](docs/spark/abi.md): the host binding ABI
* [docs/renderer.md](docs/renderer.md): the render pipeline
* [docs/rpc.md](docs/rpc.md): the editor control API
* [docs/games-report.md](docs/games-report.md): four games built with Ember (arena FPS, kart racer, orbital puzzle, swarm strategy), their performance, and what building them changed in the engine
* [AGENTS.md](AGENTS.md): contributor rules and recipes; `.claude/skills/` holds the agent playbooks

## Development

```sh
cargo fmt --all
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
cargo bench -p spark-lang
```

`projects/sandbox` is the test scene: it uses every component, physics body
type, rendering feature and the entire Spark API (`scripts/api_test.spk`).
`cargo test -p ember-runtime --test sandbox` runs it headless and checks the
results. `projects/tetris` is a complete game written in Spark; its test plays
it through simulated input until game over. `projects/orbit` (Seedfall
Orbit) is an orbital-mechanics puzzle: script-driven N-body gravity, a
trajectory predictor that integrates exactly like the physics step, and
procedurally grown trees; `--test orbit` beats every level with aims found
by the game's own predictor.
it through simulated input until game over. `projects/arena` (Cinderfall
Arena) is a fast first-person arena shooter: Quake-style movement, hitscan
and rocket weapons, two enemy types plus a heavy variant, waves, pickups,
jump pads and a lava pit; `crates/ember-runtime/tests/arena.rs` plays it
headless, including an aim-bot that clears waves. Its level, prefabs and
sounds are generated by the scripts in `projects/arena/tools/`.
it through simulated input until game over. `projects/swarm` (*Lumen Swarm*) is a
real-time swarm-defense game: one script flocks up to 400 fireflies through a
spatial hash, fights waves of shadow creatures on a flow field and drives a
day/night cycle; `tests/swarm.rs` plays it with simulated mouse input.

## License

MIT OR Apache-2.0. The sandbox HDRI (also used by the arena) is CC0 from [Poly Haven](https://polyhaven.com).
