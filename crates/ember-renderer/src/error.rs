//! Error type shared by every fallible renderer operation.

use thiserror::Error;

/// Errors produced by the renderer.
///
/// Asset-related failures (corrupt glTF, undecodable images, malformed HDR files) are always
/// reported through this type; the renderer never panics on bad asset data.
#[derive(Debug, Error)]
pub enum RenderError {
    /// No GPU adapter matching the requested options could be found.
    #[error("no suitable GPU adapter found: {0}")]
    NoAdapter(String),
    /// The adapter refused to create a logical device.
    #[error("failed to create GPU device: {0}")]
    DeviceCreation(String),
    /// The window surface could not be created or configured.
    #[error("surface error: {0}")]
    Surface(String),
    /// An image (PNG/JPEG) could not be decoded.
    #[error("image decode error: {0}")]
    ImageDecode(String),
    /// An HDR environment map could not be decoded.
    #[error("HDR decode error: {0}")]
    HdrDecode(String),
    /// A glTF/GLB document is malformed or references unavailable data.
    #[error("glTF import error: {0}")]
    Gltf(String),
    /// Caller supplied data that is invalid (sizes, lengths, index ranges, ...).
    #[error("invalid input: {0}")]
    InvalidInput(String),
    /// A requested resource exceeds the device limits.
    #[error("resource exceeds device limits: {0}")]
    LimitExceeded(String),
    /// Reading back GPU memory failed.
    #[error("GPU readback failed: {0}")]
    Readback(String),
    /// Waiting for submitted GPU work failed (device lost or timed out).
    #[error("waiting for the GPU failed: {0}")]
    Wait(String),
}

impl From<gltf::Error> for RenderError {
    fn from(err: gltf::Error) -> Self {
        Self::Gltf(err.to_string())
    }
}
