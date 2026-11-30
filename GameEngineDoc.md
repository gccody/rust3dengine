# AI Game Engine (Rust + Custom Scripting Language)

We're building a production-grade, simple and straight-forward 3D Game Engine for Windows, macOS, and Linux (Ubuntu 24+). This is professional-grade software that needs to be stable, fully-tested, and real-world deployable. No hacks, no shortcuts - solid as a rock.

## Dev Workflow
* Ask questions only when absolutely necessary - work autonomously.
* IMPORTANT! DO NOT look outside of the working directory or use other code on my computer as reference.
* Start by asking a question to determine the engine name and custom scripting language name. Suggest a few options for both.
* Testing is of the utmost importance - use `cargo test` extensively with unit and integration tests for both the engine and the custom scripting language compiler/VM.
* Setup a scene used for testing, which tests every single feature in the engine - all components, physics, rendering features, and the entire custom scripting API.
* Do things properly, this is production-grade and not a hack project.
* Create `AGENTS.md` and relevant skills to support development, containing concrete development guidelines, Rust workspace rules, and language grammar/ABI specs.
* Code style to follow idiomatic Rust (`cargo fmt` and strict `cargo clippy -- -D warnings`). Avoid `unsafe` unless strictly required for FFI/performance, and document every `unsafe` block thoroughly.
* Create a git repository, commit, and push to GitHub repo. IMPORTANT: run `cargo clippy`, `cargo test`, and a code review before committing, ensuring all changes comply with code style, production-grade quality standards, and pass all tests.

## Tech Stack
* **Core Language:** Rust (latest stable, organized as a Cargo workspace)
* **Windowing & Graphics:** `winit` and `wgpu` (targeting Vulkan on Windows/Linux and Metal on macOS)
* **Math:** `glam` for SIMD-accelerated math
* **Audio:** `kira` or `rodio` for audio playback and spatial sound
* **Editor UI:** `egui` (integrated cleanly with `wgpu` and `winit`)
* **Physics:** `rapier3d` for 3D rigid-body and collider physics
* **Scripting:** A custom-built, performance-oriented scripting language designed and implemented from scratch in Rust (details below)

## Basic Architecture
* Cargo workspace separating core crates (`engine-core`, `engine-renderer`, `engine-physics`, `script-lang`, `engine-editor`, `engine-runtime`).
* Need an editor to build games - either toggled via a Cargo feature flag (stripped from release/distribution builds) or a standalone binary sharing core crates.
* Archetype or sparse-set ECS (custom-built or `hecs`/`bevy_ecs`) to author scenes with entities and components, with clean serialization (e.g., RON or JSON) for scenes and prefabs.
* Ability to "export" a game - a standalone release executable and packed asset bundle that runs the game without editing UI.
* Editor needs to be fully controllable by AI agents (via an embedded JSON-RPC / CLI / IPC server) - I should be able to ask you to build me a game like Tetris, and you should have all the tools available to inspect the scene, create entities/scripts, run play mode, and verify state without my intervention.

## Custom Scripting Language Specification
Design and implement a custom scripting language optimized for **high runtime performance** and **ergonomic game development**. Make deliberate architectural choices for the best balance of execution speed, memory safety, and ease of use:
* **Execution Model:** Choose and justify the best architecture for game-loop speed (e.g., a register-based bytecode VM with NaN-boxing/inline value representation, or ahead-of-time/Cranelift JIT compilation) with zero-GC or deterministic low-latency memory management (such as arenas, reference counting, or value types) to prevent frame-time spikes.
* **Syntax & Ergonomics:** Clean, low-ceremony syntax tailored for games (first-class support for `vec2`, `vec3`, `quat`, entity handles, and lifecycle hooks like `on_start`, `on_update(dt)`, `on_collision`), strong optional/inferred static typing for fast compilation and zero-overhead FFI calls into Rust ECS components.
* **Hot-Reloading & Diagnostics:** Fast sub-100ms compilation, clear error messages with line/column spans, and live script hot-reloading inside the editor without losing scene state.
* **Test Suite:** Comprehensive compiler, type-checker, and VM/runtime tests covering edge cases, memory safety, and performance benchmarks.

## 3D Renderer (`wgpu`)
* Import glTF / GLB meshes with PBR materials, textures, and hierarchy
* Editor viewport with 3D transform gizmos (translate, rotate, scale) to position entities in the world
* Physically Based Rendering (PBR) metallic-roughness workflow
* Image-Based Lighting (IBL) with HDRI environment maps (using HDRIs from `https://polyhaven.com`)
* Directional light with cascaded or soft shadow maps (PCF)
* Screen-Space Ambient Occlusion (SSAO)
* HDR render pipeline with ACES/AgX tonemapping and bloom

## 3D Physics (`rapier3d`)
* Rigid bodies, colliders, raycasting, and collision events
* Controllable and queryable from the custom scripting language, authored via components in the editor

## Behavior & Scripting API
* Attach custom language scripts as components on entities
* Read/write transforms, materials, physics forces/velocities, and custom component fields from scripts
* Entity creation, destruction, querying, and prefab instantiation at runtime
* Input handling (keyboard, mouse, delta time) exposed cleanly to scripts
