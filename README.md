<img src="assets/icon.svg" width="64" height="64" alt="">

# Ember

Ember is a free 3D game engine for making your own games: walk-around
adventures, obstacle courses, racers, shooters, puzzles. You build levels in
the **editor**, give objects behaviour with **Spark**, a small scripting
language that is easy to pick up (and familiar if you know Lua or Roblox),
press **Play** to try them, and export a game your friends can run on
Windows, macOS or Linux.

![The Ember editor with the starter game open](docs/images/editor.png)

## Get started

1. **Get the editor.** Download the editor package for your system and unzip
   it (packages are built with `tools/build_dist.py`; to build the editor
   yourself, see [Building from source](#building-from-source)).
2. **Run `ember-editor`.** The project launcher opens.
3. **Click New Project**, keep the **Starter game** template and click
   **Create & Open**. Press **Play** (the triangle at the top), click the
   Scene view and run around: WASD walks, Space jumps.
4. **Follow the interactive tutorial.** It starts by itself the first time
   and walks you through making a player, giving it a script, playing and
   adding a coin (**Help → Interactive Tutorial** brings it back).
5. **Make your first game** with
   **[the Getting Started guide](docs/getting-started.md)** (**Help →
   Getting Started** in the editor): an obstacle course without code in 15
   minutes, or a coin game with score, win, lose, restart and export in 30.

Coming from Lua, Roblox or LÖVE?
**[docs/spark/coming-from-lua.md](docs/spark/coming-from-lua.md)** maps what
you know to Spark. Every key and panel of the editor is in the
**[Editor cheat sheet](docs/editor-reference.md)**.

## What is inside

Ember is written in Rust. It ships with an editor, a standalone player and
an exporter, and every editor feature can be driven over a JSON-RPC API, so
AI agents and scripts can build and test games without a human at the
keyboard.

| | |
|---|---|
| **Rendering** | wgpu (Vulkan / Metal / DX12): PBR metallic-roughness, image-based lighting from rotatable HDRIs, directional, point and spot lights with color temperatures, cascaded sun shadows and a budgeted shadow atlas for point/spot lights, distance and height fog, SSAO, MSAA or FXAA, HDR pipeline with bloom, eye adaptation, ACES/AgX tonemapping and color grading (white balance, lift/gamma/gain, LUTs, vignette), orthographic cameras, debug views, `.material.ron` material assets with hot reload, glTF/GLB import with vertex colors, texture transforms and WebP textures |
| **Animation** | glTF clips (translation/rotation/scale and morph weights; step, linear, cubic spline), GPU skinning and morph targets in every pass, layered animators with crossfades and additive blending, exactly-once animation events, root motion, easing curves for tweening |
| **Physics** | rapier3d rigid bodies (dynamic, fixed, kinematic) with per-axis locks and explicit mass/centre of mass; box/sphere/capsule/cylinder, convex-hull, triangle-mesh and heightfield colliders (from models, from point and triangle lists stored in the scene, or from a glTF file's `OMI_physics_*` collision); named collision layers and masks; sensors; collision and contact-impact events (point, normal, impulse); ray, ray-all, shape-cast and overlap queries; fixed/hinge/slider/ball/distance/spring joints with limits, motors and break force; kinematic character controller; render interpolation; deterministic |
| **Audio** | kira playback: music streaming, mixer buses with effects, voice priorities and stealing, pause-aware buses, 3D attenuation/cones/doppler ([docs](docs/audio.md)) |
| **Scripting** | Spark: a statically typed language compiled to a register bytecode VM, with `vec2`/`vec3`/`quat`/`entity` as first-class types, modules (`import`), structs, enums with exhaustive `match`, maps, format strings, typed messages between entities, "did you mean" diagnostics, lifecycle hooks, reference counting instead of a GC, and hot reload that keeps scene state (and migrates changed struct layouts) |
| **ECS** | Archetype ECS (hecs) with stable entity ids, RON scenes and prefabs, subtree activation (inactive entities are not drawn, simulated or scripted) |
| **Scenes & prefabs** | Compact, diff-friendly RON files (defaults omitted, versioned with migrations); linked prefab instances with per-component overrides, apply/revert/unpack, nested prefabs and a prefab edit mode; atomic scene switches with `on_destroy`, persistent entities, additive and asynchronous loading; hot reload of scripts, textures, models, sounds and prefabs |
| **Input** | Keyboard, mouse and hot-pluggable gamepads (gilrs, rumble); rebindable input actions from `input.ron` with radial/axial deadzones and 2D composites; typed text for name entry; exact press/release edges in both `on_update` and `on_fixed_update` |
| **Saves** | Typed save slots and player preferences in the per-user data directory: atomic writes, checksummed versioned format, validated slot names; in-memory while playing in the editor |
| **Editor** | egui: hierarchy, inspector, transform gizmos, play/pause/step, console, asset browser, script editor with live diagnostics and a debugger, undo/redo; ready-to-play gameplay pieces (spawn point, checkpoint, kill zone, goal, coin, moving platform, enemy, game rules + HUD), script templates, a CC0 starter content library and a guided first-run tutorial |
| **Automation** | Localhost JSON-RPC server (100+ methods, including simulated gamepads and typed text), `ember-ctl` CLI client, headless mode |
| **Shipping** | `ember-editor export` produces a standalone executable (a `.app` bundle on macOS) and a checksummed `.pak` asset bundle for Windows, macOS or Linux, from any of them given a player built for the target (`tools/build_dist.py` packages the editor, also cross-built for Windows on Linux, with ~40 MB release players for Linux and Windows, found automatically; the export dialog warns before shipping a debug player and says what is missing and how to get it); exported games pause on Escape with a Resume / Quit menu unless the game uses Escape; the player writes rotating log files, crash reports and minidumps of native crashes (segfaults, aborts; via an out-of-process monitor) to the per-user data directory, recovers from lost surfaces and GPU devices, scales HUDs on HiDPI displays, lets games switch fullscreen/resolution/vsync at runtime, and runs without a console window on Windows; every file the engine saves is written atomically |

## Building from source

```sh
# Requirements: Rust (stable), a Vulkan/Metal/DX12 GPU.
# Linux packages: pkg-config libasound2-dev libudev-dev libxkbcommon-dev libwayland-dev libdbus-1-dev
cargo build --release

# Open the feature showcase / test scene in the editor
cargo run --release -p ember-editor -- --project projects/sandbox

# Project launcher (recent projects, new project from a template, open folder)
cargo run --release -p ember-editor

# Or from the command line
cargo run --release -p ember-editor -- new games/my_game --name "My Game"
cargo run --release -p ember-editor -- --project games/my_game

# Run a project without the editor
cargo run --release -p ember-runtime --bin ember-player -- --project projects/sandbox

# Record it offscreen at a fixed 60 fps into PNG frames (docs/movie.md)
cargo run --release -p ember-runtime --bin ember-player -- --project projects/sandbox --write-movie /tmp/frames

# Export a standalone game
cargo run --release -p ember-editor -- export --project projects/sandbox --out dist/sandbox
./dist/sandbox/ember-sandbox

# Export for Windows from Linux (once: rustup target add x86_64-pc-windows-gnu
# and install MinGW-w64, e.g. sudo apt install gcc-mingw-w64-x86-64)
cargo build --release -p ember-runtime --bin ember-player --target x86_64-pc-windows-gnu
cargo run --release -p ember-editor -- export --project projects/sandbox --out dist/sandbox-win --target windows

# Package the editor for people without a Rust toolchain: a folder with the
# editor and release players for Linux and Windows (players/),
# which the export dialog and command line find automatically
python3 tools/build_dist.py
python3 tools/build_dist.py --os windows   # the Windows editor package, cross-built
dist/ember-0.1.0-linux/ember-editor export --project projects/sandbox --out dist/sandbox-win --target windows
```

No environment setup is needed: when the editor or player is started from
a terminal that did not inherit the desktop session (IDE terminals, SSH,
launchers), they find the user's running Wayland or X11 session themselves.
Use `--headless` to run the editor without a window.

Editor controls: right-drag to look around (hold it and use WASD/QE to fly),
Shift+middle-drag or Alt+left-drag to orbit around the selection (Ctrl+Alt
where the window manager takes Alt+drag; dragging the orientation widget
works with the left button alone; the middle button can orbit instead of pan
in Preferences), middle-drag to pan, scroll to zoom, F to frame the selection, Alt+J/H/K for orthographic
top/front/right views (Alt+G back to perspective), Ctrl+1..9 to save a view
and 1..9 to return to it, M for the ruler, W/E/R/T to switch gizmo modes,
snapping on by default with Ctrl to invert it (`[`/`]` halve/double the step, hold V and drag from a vertex to
snap it onto another, hold S to drop onto a surface), Ctrl+Z/Y to undo/redo,
Ctrl+S to save, Ctrl+D to duplicate, Del to delete. The placement palette
(toolbar) places blockout pieces and prefabs with a click, B places again.
While playing, click the viewport to send input to the game and press
Shift+Esc to release it. These are the default keys; Help → Keyboard
Shortcuts changes them.

## A Spark script

```spark
// Attach to an entity with a Rigid Body (lock rotation) and a Collider.
export var speed: float = 5.0
export var jump_speed: float = 5.0

fn on_fixed_update(dt: float) {
    // WASD moves at a fixed speed; gravity keeps the vertical velocity.
    let dir = vec3(input.axis("A", "D"), 0, input.axis("W", "S"))
    var v = self.velocity
    if dir.length() > 0.0 {
        let d = dir.normalized() * speed
        v.x = d.x
        v.z = d.z
    } else {
        v.x = v.x * 0.8
        v.z = v.z * 0.8
    }
    self.velocity = v
}

fn on_update(dt: float) {
    let grounded = physics.raycast_from(self, self.world_position, vec3(0, -1, 0), 1.1)
    if grounded and input.key_pressed("Space") {
        var v = self.velocity
        v.y = jump_speed
        self.velocity = v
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

* [docs/getting-started.md](docs/getting-started.md): the first-game tutorial
* [docs/editor-reference.md](docs/editor-reference.md): the editor cheat sheet (panels, keys, building, debugging, exporting)
* [docs/spark/coming-from-lua.md](docs/spark/coming-from-lua.md): Spark for Lua, Roblox and LÖVE developers
* [docs/architecture.md](docs/architecture.md): crates, data flow, determinism
* [docs/scripting-api.md](docs/scripting-api.md): the engine API available to Spark
* [docs/spark/spec.md](docs/spark/spec.md): the Spark language reference and grammar
* [docs/spark/abi.md](docs/spark/abi.md): the host binding ABI
* [docs/renderer.md](docs/renderer.md): the render pipeline
* [docs/ui.md](docs/ui.md): game UI (menus, HUDs, widgets, layouts)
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

`projects/starter` is the default new-project template, a small finished
game (island, player, follow camera, coins, HUD, win/lose, restart);
`--test starter` plays it. `projects/sandbox` is the test scene: it uses
every component, physics body type, rendering feature and the entire Spark
API (`scripts/api_test.spk`, on the "API Test" entity, which is inactive so
newcomers see a clean scene — tick it active and press Play to run it).
`cargo test -p ember-runtime --test sandbox` runs it headless and checks the
results. `projects/tetris` is a complete game written in Spark; its test plays
it through simulated input until game over. `projects/orbit` (Seedfall
Orbit) is an orbital-mechanics puzzle: script-driven N-body gravity, a
trajectory predictor that integrates exactly like the physics step, and
procedurally grown trees; `--test orbit` beats every level with aims found
by the game's own predictor. `projects/arena` (Cinderfall
Arena) is a fast first-person arena shooter: Quake-style movement, hitscan
and rocket weapons, two enemy types plus a heavy variant, waves, pickups,
jump pads and a lava pit; `crates/ember-runtime/tests/arena.rs` plays it
headless, including an aim-bot that clears waves. Its level, prefabs and
sounds are generated by the scripts in `projects/arena/tools/`.
`projects/swarm` (*Lumen Swarm*) is a
real-time swarm-defense game: one script flocks up to 400 fireflies through a
spatial hash, fights waves of shadow creatures on a flow field and drives a
day/night cycle; `tests/swarm.rs` plays it with simulated mouse input.

## License

MIT OR Apache-2.0. The sandbox HDRI (also used by the arena) is CC0 from [Poly Haven](https://polyhaven.com).
