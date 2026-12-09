//! # ember-navigation
//!
//! Engine-agnostic navigation for the Ember engine:
//!
//! * **Baking** ([`NavMeshBuilder`]): Recast-style voxelisation of a triangle soup into a
//!   heightfield, walkable filtering by slope, step height and clearance, erosion by the
//!   agent radius, watershed regions, simplified contours, convex polygons and
//!   height-accurate detail meshes. Baking is tiled (and parallel), so large worlds stay
//!   bounded in memory and a local change rebakes only the tiles it touches. Every
//!   setting is validated and the work is bounded ([`BakeConfig::max_cells`]): bad input
//!   gives a typed [`BakeError`], never an out-of-memory abort.
//! * **The mesh** ([`NavMesh`]): tiles stitched along their borders, area types with
//!   traversal costs, off-mesh links (straight ladders, parabolic jump arcs, teleporters),
//!   one mesh per agent type ([`NavMesh::agent_type`]).
//! * **Queries** ([`NavQuery`], [`raycast`], [`random_point`], [`move_along_surface`]):
//!   A* with funnel string-pulling, partial paths to the closest reachable point,
//!   nearest points, walkability raycasts and random reachable points.
//! * **Obstacles** ([`Obstacle`]): boxes and cylinders that carve the mesh by rebaking the
//!   tiles they touch ([`NavMeshBuilder::rebake_region`]).
//! * **Crowds** ([`Crowd`]): path following, arrival, separation and ORCA local avoidance
//!   for many agents, in deterministic order.
//! * **Serialisation** ([`encode`], [`decode`]): a compact, versioned, checksummed binary
//!   format whose decoder validates everything and never panics on untrusted bytes.
//!
//! Like `ember-animation`, the crate depends only on `glam` (and `thiserror`): it knows
//! nothing about entities, assets or physics. The runtime collects geometry from the
//! scene, owns the agents' entities and applies the crowd's velocities. All results are
//! deterministic: the same input produces byte-identical meshes and identical paths and
//! crowd motion on every run.

mod bake;
mod compact;
mod config;
mod contour;
mod crowd;
mod detail;
mod error;
mod geometry;
mod heightfield;
mod navmesh;
mod polymesh;
mod query;
mod serialize;

pub use bake::{BakeStats, NavMeshBuilder, TileGrid, sanitize_area_costs};
pub use config::{
    ALL_AREAS, AREA_DEFAULT, AREA_NONE, BakeConfig, Derived, MAX_AREAS, MAX_VERTS_PER_POLY,
};
pub use crowd::{
    AgentId, AgentParams, AgentState, Crowd, CrowdAgent, CrowdEvent, CrowdObstacle, MoveRequest,
};
pub use error::{BakeError, DecodeError};
pub use geometry::{
    Aabb, AreaShape, AreaVolume, InputGeometry, MAX_PRISM_POINTS, Obstacle, ObstacleShape,
};
pub use navmesh::{
    ARC_SEGMENTS, Link, LinkConnection, LinkKind, MAX_JUMP_HEIGHT, MAX_OFF_MESH_LINKS,
    MAX_POLYS_PER_TILE, MAX_TILES, NavMesh, NavMeshParams, NavPoly, NavTile, NodeRef, OffMeshLink,
    PolyVerts, QueryFilter,
};
pub use query::{
    DEFAULT_EXTENTS, DEFAULT_MAX_NODES, NavPath, NavQuery, NavRng, PathPoint, PointKind,
    RaycastHit, move_along_surface, optimize_corridor, path_length, points_length_on, random_point,
    random_point_in_poly, raycast, straight_path,
};
pub use serialize::{FORMAT_VERSION, MAX_ENCODED_BYTES, decode, encode};

/// Re-export of the math library used in the public API.
pub use glam;
