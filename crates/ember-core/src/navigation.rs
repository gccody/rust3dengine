//! Navigation components: [`NavMeshSurface`], [`NavAgent`], [`NavObstacle`], [`NavLink`]
//! and [`NavArea`].
//!
//! They are plain data (scene files, undo, reflection and RPC handle them generically);
//! `ember-navigation` does the work and `ember-runtime` connects the two. A scene has one
//! navmesh per *agent type*: agents of different sizes (a rat, a soldier, a tank) need
//! meshes eroded and filtered for their radius, height, step and slope, so each
//! [`NavMeshSurface`] bakes the mesh of one `agent_type` and each [`NavAgent`] walks on the
//! mesh of its own type (the lowest-id surface wins when two share a type). The surface
//! holds the bake settings and the path of the baked asset. Which geometry is baked follows a fixed,
//! documented rule (see [`NavGeometrySource`]): static colliders by default, so the navmesh
//! matches what agents collide with.

use glam::{Vec2, Vec3};
use serde::{Deserialize, Serialize};

/// Which scene geometry a [`NavMeshSurface`] bakes.
///
/// Geometry is *static* when neither the entity nor an ancestor has a rigid body other
/// than `Fixed`. Entities with a [`NavAgent`] or [`NavObstacle`] (and their descendants)
/// are never baked: agents move and obstacles carve at runtime.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum NavGeometrySource {
    /// Static, non-sensor colliders whose layers intersect [`NavMeshSurface::layers`]
    /// (primitive shapes and mesh colliders). Matches what agents collide with.
    #[default]
    Colliders,
    /// Static mesh renderers (render geometry, e.g. a level without colliders).
    Meshes,
    /// Both colliders and meshes.
    Both,
}

/// Bake settings of one navmesh of the scene (the one for agents of `agent_type`) and
/// where the baked result is stored. The bake covers the whole scene, or the box `bounds`
/// around this entity when it is non-zero.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct NavMeshSurface {
    /// Which agents walk on this mesh ([`NavAgent::agent_type`]); one surface per type.
    /// Type 0 is the default (scenes from before agent types have only type 0).
    pub agent_type: u32,
    /// Radius of the agents (m); walls are kept this far away.
    pub agent_radius: f32,
    /// Height of the agents (m); lower spaces are not walkable.
    pub agent_height: f32,
    /// Steepest walkable slope (degrees).
    pub max_slope_degrees: f32,
    /// Highest step agents climb without a link (m).
    pub step_height: f32,
    /// Horizontal voxel size (m): smaller is more precise and slower (about radius / 2).
    pub cell_size: f32,
    /// Vertical voxel size (m), about half the cell size.
    pub cell_height: f32,
    /// Walkable islands smaller than this are dropped (m²).
    pub min_region_area: f32,
    /// Regions smaller than this merge into neighbours (m²).
    pub merge_region_area: f32,
    /// Longest polygon edge along walls (m); 0 for no limit.
    pub max_edge_length: f32,
    /// How far simplified edges may deviate from the voxel outline (m).
    pub max_edge_error: f32,
    /// Spacing of the detail height samples (m); 0 keeps polygons flat between vertices.
    pub detail_sample_distance: f32,
    /// Largest height error of the detail mesh (m).
    pub detail_max_error: f32,
    /// Tile size in cells; obstacles rebake only the tiles they touch.
    pub tile_size: u32,
    /// Which geometry is baked.
    pub geometry: NavGeometrySource,
    /// Collision layers baked when baking colliders (bit `i` = layer `i`).
    pub layers: u32,
    /// Half size of the bake box around this entity; zero bakes the whole scene.
    pub bounds: Vec3,
    /// Project-relative path of the baked `.navmesh` asset (set by the editor's bake).
    pub baked_path: String,
    /// Without a baked asset, bake when the game starts (logged in the console).
    pub bake_at_runtime: bool,
    /// Cost multiplier per area id (index = area; missing entries cost 1). Area 1 is the
    /// default walkable area, area 0 is never walkable.
    pub area_costs: Vec<f32>,
}

impl Default for NavMeshSurface {
    fn default() -> Self {
        Self {
            agent_type: 0,
            agent_radius: 0.4,
            agent_height: 1.8,
            max_slope_degrees: 45.0,
            step_height: 0.4,
            cell_size: 0.2,
            cell_height: 0.1,
            min_region_area: 2.0,
            merge_region_area: 8.0,
            max_edge_length: 12.0,
            max_edge_error: 0.25,
            detail_sample_distance: 1.2,
            detail_max_error: 0.1,
            tile_size: 64,
            geometry: NavGeometrySource::Colliders,
            layers: u32::MAX,
            bounds: Vec3::ZERO,
            baked_path: String::new(),
            bake_at_runtime: true,
            area_costs: Vec::new(),
        }
    }
}

/// An entity that walks on the navmesh: `set_destination` plans a path and, with
/// `auto_move`, the engine moves the entity along it each fixed step, avoiding other
/// agents. Movement goes through the entity's character controller when it has one, its
/// velocity when it has a dynamic rigid body, and its transform otherwise.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct NavAgent {
    /// Which navmesh the agent walks on: the one whose [`NavMeshSurface::agent_type`]
    /// matches (the default type's mesh, with a console warning, when there is none).
    pub agent_type: u32,
    /// Top speed (m/s).
    pub speed: f32,
    /// Largest change of velocity per second (m/s²).
    pub acceleration: f32,
    /// Turning speed (degrees/s) used to face the direction of motion; 0 never turns.
    pub angular_speed: f32,
    /// Radius used for avoidance (m).
    pub radius: f32,
    /// Height (m).
    pub height: f32,
    /// Stop this far from the destination (m).
    pub stopping_distance: f32,
    /// Areas the agent may walk on (bit `a` = area `a`).
    pub area_mask: u32,
    /// 0 is the most important; agents with a higher number give way (0..=99).
    pub avoidance_priority: f32,
    /// Steer around other agents and non-carving obstacles.
    pub avoidance: bool,
    /// Move the entity; when off, scripts read `nav_velocity()` and move it themselves.
    pub auto_move: bool,
    /// Height of the entity's origin above the navmesh surface (e.g. half a capsule).
    pub base_offset: f32,
    /// Tilt the entity with the slope of the navmesh under it (at `angular_speed`) instead
    /// of keeping it upright, e.g. for vehicles and animals on hills. Off: only the yaw
    /// turns, and the entity's rotation is replaced by an upright one.
    pub align_to_surface: bool,
}

impl Default for NavAgent {
    fn default() -> Self {
        Self {
            agent_type: 0,
            speed: 3.5,
            acceleration: 8.0,
            angular_speed: 360.0,
            radius: 0.4,
            height: 1.8,
            stopping_distance: 0.1,
            area_mask: u32::MAX,
            avoidance_priority: 50.0,
            avoidance: true,
            auto_move: true,
            base_offset: 0.0,
            align_to_surface: false,
        }
    }
}

/// Shape of a [`NavObstacle`] in the entity's local space (scaled by its scale).
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub enum NavObstacleShape {
    /// A box.
    Box {
        /// Half size.
        half_extents: Vec3,
    },
    /// An upright cylinder.
    Cylinder {
        /// Radius.
        radius: f32,
        /// Full height.
        height: f32,
    },
}

impl Default for NavObstacleShape {
    fn default() -> Self {
        Self::Box {
            half_extents: Vec3::splat(0.5),
        }
    }
}

/// A moving or movable obstacle. Carving obstacles cut a hole into the navmesh (the
/// tiles under them are rebaked when they move more than `move_threshold`); others are
/// avoided by agents' local steering only.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct NavObstacle {
    /// Shape.
    pub shape: NavObstacleShape,
    /// Offset of the shape from the entity origin (local space).
    pub center: Vec3,
    /// Cut the shape out of the navmesh (paths go around it).
    pub carve: bool,
    /// Distance (m) or angle (≈ radians) the obstacle must move before it carves again.
    pub move_threshold: f32,
}

impl Default for NavObstacle {
    fn default() -> Self {
        Self {
            shape: NavObstacleShape::default(),
            center: Vec3::ZERO,
            carve: true,
            move_threshold: 0.1,
        }
    }
}

/// How agents traverse a [`NavLink`] (unless it is a teleporter).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum NavLinkKind {
    /// Along the straight line at the agent's speed (ladders, ramps).
    #[default]
    Straight,
    /// Along a parabolic arc peaking `jump_height` above the higher end (gaps, ledges,
    /// drops).
    Jump,
}

/// An off-mesh link (jump, drop, ladder, teleporter) from `start` to `end`, both in the
/// entity's local space, so moving the entity moves the link.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct NavLink {
    /// Start point (local space).
    pub start: Vec3,
    /// End point (local space).
    pub end: Vec3,
    /// Usable in both directions.
    pub bidirectional: bool,
    /// Multiplier of the link's length in path costs.
    pub cost: f32,
    /// Area id (agents whose `area_mask` excludes it do not use the link).
    pub area: u8,
    /// How far from the mesh each end may be (m).
    pub radius: f32,
    /// Agents jump to the end instantly instead of moving along the link (overrides
    /// `kind`).
    pub teleport: bool,
    /// Straight line or jump arc.
    pub kind: NavLinkKind,
    /// Apex of a `Jump` arc above the higher end (m).
    pub jump_height: f32,
}

impl Default for NavLink {
    fn default() -> Self {
        Self {
            start: Vec3::ZERO,
            end: Vec3::new(0.0, 0.0, 2.0),
            bidirectional: true,
            cost: 1.0,
            area: 1,
            radius: 0.5,
            teleport: false,
            kind: NavLinkKind::Straight,
            jump_height: 1.0,
        }
    }
}

/// Shape of a [`NavArea`] volume.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum NavAreaShape {
    /// A box of half size `volume`.
    #[default]
    Box,
    /// An upright cylinder (along the entity's local Y): radius `volume.x`, half height
    /// `volume.y`.
    Cylinder,
    /// The outline [`NavArea::points`] (local X/Z) extruded `volume.y` up and down; convex
    /// or not (it should not cross itself).
    Polygon,
}

/// Most corners of a [`NavAreaShape::Polygon`] outline.
pub const MAX_NAV_AREA_POINTS: usize = 256;

/// Marks the navmesh area of this entity's baked geometry (roads, mud, no-go: area 0), or,
/// with `volume`, of the walkable surface inside a box, cylinder or extruded polygon
/// around the entity.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct NavArea {
    /// Area id (0 = not walkable, 1 = default, up to 31).
    pub area: u8,
    /// Size of the volume in local space (entity scale applies), read by `shape`: a box's
    /// half size, a cylinder's radius (`x`) and half height (`y`), a polygon's half height
    /// (`y`). `None` applies the area to the entity's own geometry only.
    pub volume: Option<Vec3>,
    /// Shape of the volume.
    pub shape: NavAreaShape,
    /// Outline corners `(x, z)` of a [`NavAreaShape::Polygon`] volume in local space
    /// (3 to [`MAX_NAV_AREA_POINTS`], either winding).
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub points: Vec<Vec2>,
}

impl Default for NavArea {
    fn default() -> Self {
        Self {
            area: 1,
            volume: None,
            shape: NavAreaShape::Box,
            points: Vec::new(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn area_shapes_round_trip_and_old_areas_load_as_boxes() {
        let a = NavArea {
            area: 0,
            volume: Some(Vec3::new(0.0, 1.0, 0.0)),
            shape: NavAreaShape::Polygon,
            points: vec![Vec2::ZERO, Vec2::X, Vec2::Y],
        };
        assert_eq!(
            ron::from_str::<NavArea>(&ron::to_string(&a).unwrap()).unwrap(),
            a
        );
        let old = ron::from_str::<NavArea>("(area: 3, volume: Some((1.0, 2.0, 3.0)))").unwrap();
        assert_eq!(old.shape, NavAreaShape::Box);
        assert!(old.points.is_empty());
        assert!(!ron::to_string(&old).unwrap().contains("points"));
        let agent = ron::from_str::<NavAgent>("(speed: 2.0)").unwrap();
        assert!(!agent.align_to_surface, "older agents stay upright");
    }

    #[test]
    fn components_round_trip_through_ron_and_json() {
        let s = NavMeshSurface {
            baked_path: "navmesh/main.navmesh".into(),
            area_costs: vec![1.0, 1.0, 5.0],
            ..Default::default()
        };
        let text = ron::to_string(&s).unwrap();
        assert_eq!(ron::from_str::<NavMeshSurface>(&text).unwrap(), s);
        let a = NavAgent {
            speed: 6.0,
            ..Default::default()
        };
        let j = serde_json::to_value(a).unwrap();
        assert_eq!(serde_json::from_value::<NavAgent>(j).unwrap(), a);
        let o = NavObstacle {
            shape: NavObstacleShape::Cylinder {
                radius: 1.0,
                height: 2.0,
            },
            ..Default::default()
        };
        assert_eq!(
            ron::from_str::<NavObstacle>(&ron::to_string(&o).unwrap()).unwrap(),
            o
        );
        let l = NavLink {
            kind: NavLinkKind::Jump,
            jump_height: 2.5,
            ..NavLink::default()
        };
        assert_eq!(
            ron::from_str::<NavLink>(&ron::to_string(&l).unwrap()).unwrap(),
            l
        );
        // Scenes from before link kinds and agent types load with the defaults.
        let old = ron::from_str::<NavLink>("(start: (0.0, 0.0, 0.0), teleport: true)").unwrap();
        assert_eq!((old.kind, old.teleport), (NavLinkKind::Straight, true));
        assert_eq!(
            ron::from_str::<NavMeshSurface>("(agent_radius: 0.8)")
                .unwrap()
                .agent_type,
            0
        );
        let v = NavArea {
            area: 3,
            volume: Some(Vec3::ONE),
            ..NavArea::default()
        };
        assert_eq!(
            ron::from_str::<NavArea>(&ron::to_string(&v).unwrap()).unwrap(),
            v
        );
        // Missing fields take their defaults.
        assert_eq!(
            ron::from_str::<NavAgent>("(speed: 2.0)").unwrap().radius,
            0.4
        );
    }
}
