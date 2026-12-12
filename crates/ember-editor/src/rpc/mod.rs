//! The AI/automation control interface: JSON-RPC 2.0 over localhost TCP.

pub mod anim_graph;
pub mod authoring;
pub mod behaviours;
pub mod data_assets;
pub mod data_safety;
pub mod debug;
pub mod gameplay;
pub mod level;
pub mod lighting;
pub mod material_graph;
pub mod mesh;
pub mod methods;
pub mod multiplayer;
pub mod paint;
pub mod paths;
pub mod plugins;
pub mod prefs;
pub mod rendering;
pub mod retarget;
pub mod script_tests;
pub mod sequence;
pub mod server;
pub mod vfx;
pub mod viewport;
pub mod workflow;

pub use server::{PendingRequest, RpcClient, RpcError, RpcServer, SessionInfo, codes};
