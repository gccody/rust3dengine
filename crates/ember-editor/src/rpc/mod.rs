//! The AI/automation control interface: JSON-RPC 2.0 over localhost TCP.

pub mod debug;
pub mod gameplay;
pub mod level;
pub mod methods;
pub mod rendering;
pub mod server;
pub mod vfx;
pub mod workflow;

pub use server::{PendingRequest, RpcClient, RpcError, RpcServer, SessionInfo, codes};
