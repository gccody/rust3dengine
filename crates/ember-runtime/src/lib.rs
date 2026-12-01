//! # ember-runtime
//!
//! Runs Ember games: the [`Simulation`] game loop (physics, Spark scripts,
//! lifecycle, audio), the engine's Spark scripting API ([`bindings`]), the
//! [`animation`] system, the [`navigation`] system, the [`render`] bridge from
//! the ECS to the wgpu renderer, the `ember-player` executable and game
//! [`export`].

pub mod animation;
pub mod bindings;
pub mod bindings_animation;
pub mod bindings_audio;
mod bindings_nav;
mod bindings_physics;
pub mod display;
pub mod export;
pub mod hud;
pub mod input_map;
pub mod log;
pub mod messages;
pub mod navigation;
pub mod physics_meshes;
pub mod render;
pub mod scripts;
pub mod simulation;
pub mod state;
pub mod window;

pub use log::{EngineLog, LogEntry, LogLevel};
pub use messages::MessageStats;
pub use scripts::{Hook, ScriptDiagnostic, ScriptRuntime, ScriptStats};
pub use simulation::{Simulation, active_camera};
pub use state::{DebugLine, GameState};

/// Re-exports used by the editor and tools.
pub use ember_animation;
pub use ember_audio as audio;
pub use ember_core as core;
pub use ember_navigation;
pub use ember_physics as physics;
pub use ember_renderer as renderer;
pub use spark;
