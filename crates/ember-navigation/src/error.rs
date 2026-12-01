//! Typed errors of baking and of loading baked navmeshes.
//!
//! Both come from untrusted input (scene geometry and settings, asset bytes), so every
//! failure mode is a value the caller can show to the user, never a panic.

/// Why a bake failed.
#[derive(Clone, Debug, PartialEq, thiserror::Error)]
pub enum BakeError {
    /// A [`BakeConfig`](crate::BakeConfig) field is out of range.
    #[error("invalid bake settings: {0}")]
    InvalidConfig(String),
    /// The input geometry is malformed (index out of range, non-finite vertex, ...).
    #[error("invalid geometry: {0}")]
    InvalidGeometry(String),
    /// There is nothing to bake.
    #[error("no geometry to bake (add static colliders or meshes)")]
    NoGeometry,
    /// The voxel grid would exceed [`BakeConfig::max_cells`](crate::BakeConfig::max_cells).
    #[error(
        "the bake needs {cells} voxel columns, more than the limit of {limit}; raise cell_size or shrink the bake bounds"
    )]
    TooManyCells {
        /// Columns needed.
        cells: u64,
        /// The configured limit.
        limit: u64,
    },
    /// One tile produced more spans than
    /// [`BakeConfig::max_spans_per_tile`](crate::BakeConfig::max_spans_per_tile).
    #[error(
        "tile ({tx}, {tz}) has more than {limit} voxel spans; raise cell_height or simplify the geometry"
    )]
    TooManySpans {
        /// Tile column.
        tx: u32,
        /// Tile row.
        tz: u32,
        /// The configured limit.
        limit: u32,
    },
    /// More input triangles than
    /// [`BakeConfig::max_triangles`](crate::BakeConfig::max_triangles).
    #[error("{count} input triangles exceed the limit of {limit}")]
    TooManyTriangles {
        /// Triangles given.
        count: usize,
        /// The configured limit.
        limit: u32,
    },
    /// The geometry is too tall for the vertical cell size.
    #[error(
        "the geometry is {height} m tall, too much for cell_height {cell_height} (at most 65000 cells)"
    )]
    TooTall {
        /// Height of the geometry bounds.
        height: f32,
        /// The configured cell height.
        cell_height: f32,
    },
}

/// Why baked navmesh bytes could not be loaded.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum DecodeError {
    /// The data does not start with the navmesh magic bytes.
    #[error("not an Ember navmesh (bad magic bytes)")]
    BadMagic,
    /// The format version is not supported by this engine.
    #[error("unsupported navmesh format version {0} (this engine reads version {1})")]
    UnsupportedVersion(u32, u32),
    /// The data ends early.
    #[error("navmesh data is truncated")]
    Truncated,
    /// The checksum does not match (corrupted file).
    #[error("navmesh checksum mismatch (the file is corrupted)")]
    Checksum,
    /// A value is out of range or inconsistent.
    #[error("invalid navmesh data: {0}")]
    Invalid(String),
}
