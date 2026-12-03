//! The AI/automation control interface: JSON-RPC 2.0 over localhost TCP.

pub mod debug;
pub mod gameplay;
pub mod methods;
pub mod server;

pub use server::{PendingRequest, RpcClient, RpcError, RpcServer, SessionInfo, codes};
