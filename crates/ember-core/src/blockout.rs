//! Parametric level-blockout pieces (stairs, ramps, walls with a door or
//! window opening).
//!
//! Greyboxing a level means trying many step heights and slopes. A
//! [`Blockout`] component remembers the parameters a piece was generated
//! from, so the editor can rebuild its geometry (child entities tagged
//! [`BLOCKOUT_PART_TAG`]) whenever a parameter changes instead of the
//! designer deleting and re-creating it. The runtime ignores the component:
//! the generated parts are ordinary meshes and colliders saved with the
//! scene, so a game never depends on the generator.

use serde::{Deserialize, Serialize};

/// Tag carried by the child entities a blockout piece generated. Children
/// without it (objects a designer parented to the piece) survive a rebuild.
pub const BLOCKOUT_PART_TAG: &str = "blockout_part";

/// The shape and dimensions of a blockout piece (metres and degrees).
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub enum BlockoutShape {
    /// A straight flight of solid steps rising along local +Z, centred on
    /// the entity, resting on its local XZ plane.
    Stairs {
        /// Number of steps.
        steps: u32,
        /// Height of each step.
        rise: f32,
        /// Depth of each step (tread).
        run: f32,
        /// Width of the flight (local X).
        width: f32,
    },
    /// A slab rising along local +Z: its top surface starts on the local XZ
    /// plane and climbs at `angle_degrees` over the horizontal `length`.
    Ramp {
        /// Slope angle in degrees.
        angle_degrees: f32,
        /// Horizontal length (local Z).
        length: f32,
        /// Width (local X).
        width: f32,
        /// Slab thickness, measured perpendicular to the slope.
        thickness: f32,
    },
    /// A straight wall along local X (thickness along Z), centred on the
    /// entity and standing on its local XZ plane, with an optional
    /// rectangular opening for a door (`sill` 0) or a window. A zero
    /// opening width or height makes a solid wall.
    Wall {
        /// Length of the wall (local X).
        length: f32,
        /// Height of the wall.
        height: f32,
        /// Thickness (local Z).
        thickness: f32,
        /// Width of the opening (0: no opening).
        opening_width: f32,
        /// Height of the opening (0: no opening).
        opening_height: f32,
        /// Height of the opening's bottom edge above the ground (0 for a
        /// door).
        sill: f32,
        /// Horizontal offset of the opening's centre from the wall's
        /// centre (local X).
        offset: f32,
    },
}

impl BlockoutShape {
    /// Walkable default stairs: 8 steps of 15 cm rise and 30 cm run, 2 m wide.
    pub const DEFAULT_STAIRS: BlockoutShape = BlockoutShape::Stairs {
        steps: 8,
        rise: 0.15,
        run: 0.3,
        width: 2.0,
    };
    /// Default ramp: rises 1 m over 4 m (about 14°), 2 m wide, 20 cm thick.
    pub const DEFAULT_RAMP: BlockoutShape = BlockoutShape::Ramp {
        angle_degrees: 14.036_243,
        length: 4.0,
        width: 2.0,
        thickness: 0.2,
    };

    /// A 4 m × 3 m wall, 20 cm thick, with a centred 1.2 m × 2.1 m
    /// doorway: wide enough for a navigation agent of the default 0.4 m
    /// radius to path through at the default bake settings (an opening
    /// must be wider than the agent's diameter plus a voxel or two).
    pub const DEFAULT_DOOR_WALL: BlockoutShape = BlockoutShape::Wall {
        length: 4.0,
        height: 3.0,
        thickness: 0.2,
        opening_width: 1.2,
        opening_height: 2.1,
        sill: 0.0,
        offset: 0.0,
    };
    /// A 4 m × 3 m wall, 20 cm thick, with a centred 1.2 m × 1 m window
    /// whose sill is 1 m above the ground.
    pub const DEFAULT_WINDOW_WALL: BlockoutShape = BlockoutShape::Wall {
        length: 4.0,
        height: 3.0,
        thickness: 0.2,
        opening_width: 1.2,
        opening_height: 1.0,
        sill: 1.0,
        offset: 0.0,
    };

    /// Short lowercase name (`"stairs"`, `"ramp"`, `"wall"`).
    pub fn name(&self) -> &'static str {
        match self {
            BlockoutShape::Stairs { .. } => "stairs",
            BlockoutShape::Ramp { .. } => "ramp",
            BlockoutShape::Wall { .. } => "wall",
        }
    }
}

impl Default for BlockoutShape {
    fn default() -> Self {
        Self::DEFAULT_STAIRS
    }
}

/// Marks an entity as a parametric blockout piece whose tagged children the
/// editor regenerates from [`Blockout::shape`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Blockout {
    /// What to generate.
    pub shape: BlockoutShape,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trips_through_ron_and_json() {
        for shape in [
            BlockoutShape::DEFAULT_STAIRS,
            BlockoutShape::DEFAULT_RAMP,
            BlockoutShape::DEFAULT_DOOR_WALL,
            BlockoutShape::DEFAULT_WINDOW_WALL,
        ] {
            let b = Blockout { shape };
            let ron = ron::to_string(&b).unwrap();
            assert_eq!(ron::from_str::<Blockout>(&ron).unwrap(), b);
            let json = serde_json::to_value(b).unwrap();
            assert_eq!(serde_json::from_value::<Blockout>(json).unwrap(), b);
        }
        // Missing fields fall back to the defaults.
        assert_eq!(
            ron::from_str::<Blockout>("()").unwrap(),
            Blockout::default()
        );
        assert_eq!(BlockoutShape::DEFAULT_RAMP.name(), "ramp");
        assert_eq!(BlockoutShape::default().name(), "stairs");
        assert_eq!(BlockoutShape::DEFAULT_WINDOW_WALL.name(), "wall");
    }
}
