//! # ember-runtime
//!
//! Runs Ember games: the [`Simulation`] game loop (physics, Spark scripts,
//! lifecycle, audio), the engine's Spark scripting API ([`bindings`]), the
//! [`render`] bridge from the ECS to the wgpu renderer, the `ember-player`
//! executable and game [`export`].

pub mod bindings;
mod bindings_physics;
mod bindings_scene;
pub mod display;
pub mod export;
pub mod hud;
pub mod input_map;
pub mod log;
pub mod physics_meshes;
pub mod render;
pub mod scene_manager;
pub mod scripts;
pub mod simulation;
pub mod state;
pub mod window;

pub use log::{EngineLog, LogEntry, LogLevel};
pub use scripts::{Hook, ScriptDiagnostic, ScriptRuntime, ScriptStats};
pub use simulation::{Simulation, active_camera};
pub use state::{DebugLine, GameState};

/// Re-exports used by the editor and tools.
pub use ember_audio as audio;
pub use ember_core as core;
pub use ember_physics as physics;
pub use ember_renderer as renderer;
pub use spark;
