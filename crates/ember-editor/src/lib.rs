//! # ember-editor
//!
//! The Ember editor: an egui application for building games, plus a
//! headless mode and a JSON-RPC control server so AI agents and scripts can
//! drive every editor feature.

pub mod asset_preview;
pub mod camera;
pub mod core;
pub mod gizmo;
pub mod gui;
pub mod history;
pub mod host;
pub mod lighting_bake;
pub mod lsp;
pub mod rpc;
pub mod script_templates;
pub mod selection;
pub mod snapping;
pub mod starter_content;
pub mod templates;
