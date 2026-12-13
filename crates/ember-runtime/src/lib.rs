//! # ember-runtime
//!
//! Runs Ember games: the [`Simulation`] game loop (physics, Spark scripts,
//! lifecycle, audio), the engine's Spark scripting API ([`bindings`]), the
//! [`animation`] system, the [`navigation`] system, the [`particles`] system, the retained
//! game [`ui`], the [`render`] bridge from the ECS to the wgpu renderer (with [`lod`]
//! selection), the `ember-player` executable and game [`export`].
//!
//! Platform services for window hosts live here too: [`gamepad`] (gilrs),
//! [`window_settings`] (fullscreen/resolution/vsync requested by scripts),
//! [`surface_recovery`] and [`window::watch_device`] (lost surfaces and GPU
//! devices), and the shipping helpers [`logfile`] (rotating log files) and
//! [`crash`] (crash reports).

pub mod anim_drivers;
pub mod anim_graph;
pub mod animation;
pub mod asset_import;
pub mod bindings;
pub mod bindings_animation;
pub mod bindings_audio;
mod bindings_character;
pub mod bindings_data;
mod bindings_input;
mod bindings_lighting;
pub mod bindings_lookdev;
mod bindings_mesh;
pub mod bindings_names;
mod bindings_nav;
mod bindings_net;
mod bindings_particles;
mod bindings_paths;
mod bindings_physics;
mod bindings_platform;
mod bindings_players;
mod bindings_rebind;
mod bindings_save;
mod bindings_scene;
mod bindings_sequence;
mod bindings_shaders;
mod bindings_steam;
pub mod bindings_ui;
mod bindings_vehicle;
pub mod build_info;
pub mod console;
pub mod crash;
pub mod decals;
pub mod display;
pub mod export;
pub mod export_scripts;
pub mod export_steam;
pub mod export_targets;
pub mod export_zip;
pub mod frame_pacing;
pub mod game_icon;
pub mod gamepad;
pub mod hud;
pub mod ik;
pub mod input_map;
pub mod library;
pub mod light_textures;
pub mod lod;
pub mod log;
pub mod logfile;
pub mod material_shaders;
pub mod messages;
pub mod model_physics;
pub mod montage;
pub mod movie;
pub mod navigation;
pub mod net;
pub mod paint_mesh;
pub mod particle_collisions;
pub mod particle_meshes;
mod particle_stack;
pub mod particle_textures;
pub mod particle_trails;
pub mod particles;
pub mod paths;
pub mod pause_menu;
pub mod pe_resources;
pub mod physics_meshes;
pub mod profiling;
pub mod render;
pub mod render_effects;
pub mod render_lighting;
mod save_values;
pub mod scene_manager;
pub mod scripts;
pub mod sequencer;
pub mod settings;
pub mod signals;
pub mod simulation;
pub mod splash;
pub mod state;
pub mod steam;
pub mod submit;
pub mod surface_recovery;
pub mod testing;
pub mod text_input;
pub mod texture_cache;
pub mod ui;
pub mod window;
pub mod window_settings;
pub mod worker;

pub use log::{EngineLog, LogEntry, LogLevel};
pub use messages::MessageStats;
pub use scripts::{
    CoroutineEntry, Hook, ScriptDiagnostic, ScriptErrorInfo, ScriptErrorSummary, ScriptRemoval,
    ScriptRuntime, ScriptSeverity, ScriptStats, cut_short_note, script_diagnostics,
};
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
