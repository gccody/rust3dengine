//! # ember-runtime
//!
//! Runs Ember games: the [`Simulation`] game loop (physics, Spark scripts,
//! lifecycle, audio), the engine's Spark scripting API ([`bindings`]), the
//! [`render`] bridge from the ECS to the wgpu renderer, the `ember-player`
//! executable and game [`export`].
//!
//! Platform services for window hosts live here too: [`gamepad`] (gilrs),
//! [`window_settings`] (fullscreen/resolution/vsync requested by scripts),
//! [`surface_recovery`] and [`window::watch_device`] (lost surfaces and GPU
//! devices), and the shipping helpers [`logfile`] (rotating log files) and
//! [`crash`] (crash reports).

pub mod bindings;
mod bindings_input;
mod bindings_platform;
mod bindings_save;
pub mod crash;
pub mod display;
pub mod export;
pub mod gamepad;
pub mod hud;
pub mod input_map;
pub mod log;
pub mod logfile;
pub mod render;
pub mod scripts;
pub mod simulation;
pub mod state;
pub mod surface_recovery;
pub mod window;
pub mod window_settings;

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
