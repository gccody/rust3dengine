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

## Editor UX (professional bar)
The editor is where users spend their day; it must feel like a mainstream engine editor, not a debug tool.
* **Layout:** dockable, rearrangeable panels (hierarchy, scene view, inspector, scene settings, assets, console, one tab per open script); layout, camera, panel sizes and preferences persist per project/user; the window always fits the screen (laptops at 1366×768 included).
* **Visual design:** consistent dark theme, real UI font, icon set, aligned property grids, readable names (never `snake_case`), tooltips on every non-obvious field, empty states that explain what to do next.
* **Never lose work:** prompts before quitting / switching scenes / closing scripts with unsaved changes; external file changes detected (reload when clean, conflict banner when edited); atomic saves.
* **Hierarchy:** search, multi-select (Ctrl/Shift/box), F2 rename, keyboard navigation, drag to reparent and reorder, copy/cut/paste/duplicate with numbered names, group, visibility toggles, clear play-mode distinction.
* **Inspector:** component cards with copy/paste/reset/remove, searchable Add Component, asset and entity pickers with drag-and-drop (no typing paths or ids), multi-entity editing, smart defaults (colliders fitted to meshes, new objects placed in view, resting on the ground).
* **Scene view:** free-look + WASD fly, orbit, pan, frame; move/rotate/scale gizmos with axis, plane and screen handles, local/world space, absolute snapping with a typed step (`[`/`]` halve/double it), vertex snapping (hold V, drag from a vertex) and surface snapping with optional normal alignment; parametric blockout stairs and ramps; duplicate with offset / array duplicate; icons and helpers for lights, cameras and sounds; orientation widget; stats overlay; drop assets where you point.
* **Scripting loop:** syntax highlighting, line numbers, inline errors, click-to-jump from errors/console, auto-indent, find, hot reload keeping state, warning before playing with broken scripts.
* **Commands:** every operation in menus, shortcuts (Unity/Godot habits: Ctrl+P/F5 play, F2, Ctrl+D, Del, W/E/R…) and a searchable command palette; a shortcut reference.
* Every editor feature stays reachable over JSON-RPC and covered by tests.

## Must-have engine systems (parity checklist with Unity / Unreal / Godot)
Status is tracked in `docs/architecture.md`; each item needs tests before it counts as done.
* **Rendering:** PBR + IBL, cascaded sun shadows, shadowed point and spot lights, fog, color grading/vignette, MSAA/FXAA, transparency, debug view modes (unlit, wireframe, material channels), orthographic and multiple cameras, UV tiling/offset, particles, LOD.
* **Animation:** glTF skeletal skinning and clips, morph targets, crossfades/layers, animation events, tweening.
* **Physics:** rigid bodies, primitive + mesh/convex/heightfield colliders, collision layers and masks, ray/shape casts and overlaps, contact points/normals/impulses, joints, character controller, render interpolation; deterministic.
* **Audio:** spatial voices, streaming, mixer buses and effects, voice priority/stealing, pause with the game.
* **Input:** keyboard, mouse, gamepads, action mapping with rebinding, text input.
* **Game UI:** text, images, buttons, layout and DPI-correct scaling, custom fonts. *Status: retained UI entities (canvases with scale modes and world-space mode, anchored rects, 9-slice/filled images, rich text with custom fonts, buttons, toggles, sliders, text fields, scroll views, layout groups, content fitting, canvas groups), pointer capture, keyboard navigation, script hooks, editor presets and layout RPC — see `docs/ui.md`. Missing: dropdown, gamepad navigation (waits for input actions), RTL/complex text shaping.*
* **Scenes & assets:** linked/nested prefabs, scene switching (sync/async) with persistent entities, asset hot reload and cache invalidation, import of external files.
* **Scripting:** modules/imports, structs, enums/match, maps, typed messages between entities, actionable diagnostics, debugger.
* **Gameplay services:** save games and settings (atomic, versioned), unscaled time, entity active flag, navigation/pathfinding.
* **Shipping:** release export per OS, no console window on Windows, crash reports and log files, GPU surface-loss recovery, runtime window settings.

## Quality process
* Every change follows `AGENTS.md`: `cargo fmt`, `cargo clippy --workspace --all-targets -- -D warnings`, `cargo test --workspace`, self-review.
* **Persona reviews:** the editor is evaluated by independent reviewers role-playing different users (indie developer from Unity, technical artist from Unreal/Blender, beginner from Roblox/Scratch, Godot power user, level designer on a laptop). They drive the real GUI on a private virtual desktop (`tools/vdesk/vdesk.py`), are told only to do their job with the software, and report problems with screenshots and 1–10 scores. Work iterates until every persona is satisfied.
* **Feature reviews:** each engine system is reviewed by an independent auditor against the parity checklist, with the tests they would require before trusting it.
