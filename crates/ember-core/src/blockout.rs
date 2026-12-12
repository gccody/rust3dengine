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

/// Most steps a stair piece may have.
pub const MAX_STEPS: u32 = 200;

/// Tag carried by the child entities a blockout piece generated. Children
/// without it (objects a designer parented to the piece) survive a rebuild.
pub const BLOCKOUT_PART_TAG: &str = "blockout_part";

/// The shape and dimensions of a blockout piece (metres).
///
/// Stairs and ramps are sized the way a level designer measures them: how
/// high they climb (`height`) over how far (`length`), not by an angle or a
/// per-step size to compute. Where they sit relative to the entity's origin
/// is the piece's [`BlockoutPivot`].
///
/// Older scenes stored stairs per step (`steps`, `rise`, `run`) and ramps
/// by `angle_degrees` with a slab `thickness`; they still load (converted
/// to the same size, keeping their centred pivot).
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(from = "ShapeRepr")]
pub enum BlockoutShape {
    /// A straight flight of solid steps rising along local +Z.
    Stairs {
        /// Total height climbed (the top of the last step).
        height: f32,
        /// Total horizontal length (local Z).
        length: f32,
        /// Width of the flight (local X).
        width: f32,
        /// Number of steps; `0` derives it from the height so each step
        /// rises about [`BlockoutShape::COMFORTABLE_STEP`].
        steps: u32,
    },
    /// A solid wedge rising along local +Z from the ground at its low end
    /// to `height` at its high end, where it ends in a vertical face.
    Ramp {
        /// Height of the high end.
        height: f32,
        /// Horizontal length (local Z).
        length: f32,
        /// Width (local X).
        width: f32,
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
    /// A solid box (a floor, deck or platform), centred on the entity
    /// along X and Z and standing on its local XZ plane. Older scenes made
    /// platforms as scaled cubes; those still load as they are.
    Platform {
        /// Size along local X.
        width: f32,
        /// Size along local Z.
        depth: f32,
        /// Thickness (local Y).
        height: f32,
    },
    /// A free-standing column (pillar, post, pier), centred on the entity
    /// along X and Z and standing on its local XZ plane: a box, or a round
    /// column whose width and depth are its diameters (equal for a circle).
    Pillar {
        /// Size along local X (the diameter of a round pillar).
        width: f32,
        /// Size along local Z.
        depth: f32,
        /// Height (local Y).
        height: f32,
        /// A round column instead of a square one.
        round: bool,
    },
}

/// Where a stair or ramp piece sits relative to its entity's origin (walls
/// are always centred along their length and stand on the origin).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum BlockoutPivot {
    /// The origin is the middle of the low front edge, on the ground where
    /// the piece starts climbing: the piece extends along +Z from it. Place
    /// that point on an edge and the piece starts there.
    #[default]
    LowEdge,
    /// The origin is the centre of the footprint (what older scenes used).
    Center,
}

impl BlockoutPivot {
    /// Every pivot, in menu order.
    pub const ALL: [BlockoutPivot; 2] = [BlockoutPivot::LowEdge, BlockoutPivot::Center];

    /// Display name.
    pub fn label(self) -> &'static str {
        match self {
            BlockoutPivot::LowEdge => "Low edge",
            BlockoutPivot::Center => "Centre",
        }
    }
}

impl BlockoutShape {
    /// The step height derived step counts aim for (m): a comfortable stair
    /// that every capsule character climbs.
    pub const COMFORTABLE_STEP: f32 = 0.15;

    /// Walkable default stairs: 1.2 m up over 2.4 m (8 steps of 15 × 30 cm),
    /// 2 m wide.
    pub const DEFAULT_STAIRS: BlockoutShape = BlockoutShape::Stairs {
        height: 1.2,
        length: 2.4,
        width: 2.0,
        steps: 0,
    };
    /// Default ramp: rises 1 m over 4 m (about 14°), 2 m wide.
    pub const DEFAULT_RAMP: BlockoutShape = BlockoutShape::Ramp {
        height: 1.0,
        length: 4.0,
        width: 2.0,
    };

    /// A 4 m × 3 m wall, 20 cm thick, with a centred 1.2 m × 2.3 m
    /// doorway: tall enough for the standard 1.8 m character (and a 2 m
    /// capsule) with headroom, wide enough for a navigation agent of the
    /// default 0.4 m radius to path through at the default bake settings
    /// (an opening must be wider than the agent's diameter plus a voxel or
    /// two).
    pub const DEFAULT_DOOR_WALL: BlockoutShape = BlockoutShape::Wall {
        length: 4.0,
        height: 3.0,
        thickness: 0.2,
        opening_width: 1.2,
        opening_height: 2.3,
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
    /// A solid 4 m × 3 m wall, 20 cm thick (no opening).
    pub const DEFAULT_WALL: BlockoutShape = BlockoutShape::Wall {
        length: 4.0,
        height: 3.0,
        thickness: 0.2,
        opening_width: 0.0,
        opening_height: 0.0,
        sill: 0.0,
        offset: 0.0,
    };

    /// A 4 m × 4 m deck, 50 cm thick.
    pub const DEFAULT_PLATFORM: BlockoutShape = BlockoutShape::Platform {
        width: 4.0,
        depth: 4.0,
        height: 0.5,
    };

    /// A 50 cm square pillar, 3 m tall (a storey).
    pub const DEFAULT_PILLAR: BlockoutShape = BlockoutShape::Pillar {
        width: 0.5,
        depth: 0.5,
        height: 3.0,
        round: false,
    };

    /// Short lowercase name (`"stairs"`, `"ramp"`, `"wall"`, `"platform"`,
    /// `"pillar"`).
    pub fn name(&self) -> &'static str {
        match self {
            BlockoutShape::Stairs { .. } => "stairs",
            BlockoutShape::Ramp { .. } => "ramp",
            BlockoutShape::Wall { .. } => "wall",
            BlockoutShape::Platform { .. } => "platform",
            BlockoutShape::Pillar { .. } => "pillar",
        }
    }

    /// The number of steps a stair piece has (its `steps`, or the count
    /// derived from its height when `steps` is 0); 0 for other shapes.
    pub fn step_count(&self) -> u32 {
        match *self {
            BlockoutShape::Stairs { height, steps, .. } => {
                if steps > 0 {
                    steps
                } else {
                    auto_steps(height)
                }
            }
            _ => 0,
        }
    }

    /// Height of one step of a stair piece (0 for other shapes).
    pub fn step_rise(&self) -> f32 {
        match *self {
            BlockoutShape::Stairs { height, .. } => height / self.step_count().max(1) as f32,
            _ => 0.0,
        }
    }

    /// Depth of one step of a stair piece (0 for other shapes).
    pub fn step_run(&self) -> f32 {
        match *self {
            BlockoutShape::Stairs { length, .. } => length / self.step_count().max(1) as f32,
            _ => 0.0,
        }
    }

    /// Does this shape climb (stairs and ramps; their pivot matters)?
    pub fn climbs(&self) -> bool {
        matches!(
            self,
            BlockoutShape::Stairs { .. } | BlockoutShape::Ramp { .. }
        )
    }
}

/// The step count that makes each step of a `height` flight rise about
/// [`BlockoutShape::COMFORTABLE_STEP`] (at least 1, at most [`MAX_STEPS`]).
pub fn auto_steps(height: f32) -> u32 {
    if !height.is_finite() || height <= 0.0 {
        return 1;
    }
    (height / BlockoutShape::COMFORTABLE_STEP)
        .round()
        .clamp(1.0, MAX_STEPS as f32) as u32
}

impl Default for BlockoutShape {
    fn default() -> Self {
        Self::DEFAULT_STAIRS
    }
}

/// A present field as `Some` (RON would otherwise expect `Some(..)`).
fn some<'de, D: serde::Deserializer<'de>, T: Deserialize<'de>>(
    d: D,
) -> Result<Option<T>, D::Error> {
    T::deserialize(d).map(Some)
}

/// What a stored shape may look like: today's fields or the old ones.
#[derive(Deserialize)]
enum ShapeRepr {
    Stairs {
        #[serde(default, deserialize_with = "some")]
        height: Option<f32>,
        #[serde(default, deserialize_with = "some")]
        length: Option<f32>,
        #[serde(default, deserialize_with = "some")]
        width: Option<f32>,
        #[serde(default, deserialize_with = "some")]
        steps: Option<u32>,
        // Old per-step sizes.
        #[serde(default, deserialize_with = "some")]
        rise: Option<f32>,
        #[serde(default, deserialize_with = "some")]
        run: Option<f32>,
    },
    Ramp {
        #[serde(default, deserialize_with = "some")]
        height: Option<f32>,
        #[serde(default, deserialize_with = "some")]
        length: Option<f32>,
        #[serde(default, deserialize_with = "some")]
        width: Option<f32>,
        // Old slope and slab thickness.
        #[serde(default, deserialize_with = "some")]
        angle_degrees: Option<f32>,
        #[serde(default, deserialize_with = "some")]
        #[allow(dead_code)]
        thickness: Option<f32>,
    },
    Wall {
        length: f32,
        height: f32,
        thickness: f32,
        opening_width: f32,
        opening_height: f32,
        sill: f32,
        offset: f32,
    },
    Platform {
        width: f32,
        depth: f32,
        height: f32,
    },
    Pillar {
        width: f32,
        depth: f32,
        height: f32,
        #[serde(default)]
        round: bool,
    },
}

impl ShapeRepr {
    /// Was this written in the old format (stairs per step, ramps by angle)?
    fn is_legacy(&self) -> bool {
        match self {
            ShapeRepr::Stairs { height, rise, .. } => height.is_none() && rise.is_some(),
            ShapeRepr::Ramp {
                height,
                angle_degrees,
                ..
            } => height.is_none() && angle_degrees.is_some(),
            ShapeRepr::Wall { .. } | ShapeRepr::Platform { .. } | ShapeRepr::Pillar { .. } => false,
        }
    }
}

impl From<ShapeRepr> for BlockoutShape {
    fn from(r: ShapeRepr) -> Self {
        match r {
            ShapeRepr::Stairs {
                height,
                length,
                width,
                steps,
                rise,
                run,
            } => {
                let width = width.unwrap_or(2.0);
                match height {
                    Some(height) => BlockoutShape::Stairs {
                        height,
                        length: length.unwrap_or(height * 2.0),
                        width,
                        steps: steps.unwrap_or(0),
                    },
                    None => {
                        let n = steps.unwrap_or(8).max(1);
                        BlockoutShape::Stairs {
                            height: rise.unwrap_or(0.15) * n as f32,
                            length: run.unwrap_or(0.3) * n as f32,
                            width,
                            steps: n,
                        }
                    }
                }
            }
            ShapeRepr::Ramp {
                height,
                length,
                width,
                angle_degrees,
                ..
            } => {
                let length = length.unwrap_or(4.0);
                let height = height.unwrap_or_else(|| match angle_degrees {
                    Some(a) => length * a.to_radians().tan(),
                    None => 1.0,
                });
                BlockoutShape::Ramp {
                    height,
                    length,
                    width: width.unwrap_or(2.0),
                }
            }
            ShapeRepr::Wall {
                length,
                height,
                thickness,
                opening_width,
                opening_height,
                sill,
                offset,
            } => BlockoutShape::Wall {
                length,
                height,
                thickness,
                opening_width,
                opening_height,
                sill,
                offset,
            },
            ShapeRepr::Platform {
                width,
                depth,
                height,
            } => BlockoutShape::Platform {
                width,
                depth,
                height,
            },
            ShapeRepr::Pillar {
                width,
                depth,
                height,
                round,
            } => BlockoutShape::Pillar {
                width,
                depth,
                height,
                round,
            },
        }
    }
}

/// Marks an entity as a parametric blockout piece whose tagged children the
/// editor regenerates from [`Blockout::shape`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(from = "BlockoutRepr")]
pub struct Blockout {
    /// What to generate.
    pub shape: BlockoutShape,
    /// Where stairs and ramps sit relative to the entity's origin.
    pub pivot: BlockoutPivot,
}

impl Blockout {
    /// A piece of `shape` with the default (low edge) pivot.
    pub fn new(shape: BlockoutShape) -> Self {
        Self {
            shape,
            pivot: BlockoutPivot::LowEdge,
        }
    }
}

/// A stored [`Blockout`]: pieces saved before pivots existed were centred.
#[derive(Default, Deserialize)]
#[serde(default)]
struct BlockoutRepr {
    #[serde(deserialize_with = "some")]
    shape: Option<ShapeRepr>,
    #[serde(deserialize_with = "some")]
    pivot: Option<BlockoutPivot>,
}

impl From<BlockoutRepr> for Blockout {
    fn from(r: BlockoutRepr) -> Self {
        let legacy = r.shape.as_ref().is_some_and(ShapeRepr::is_legacy);
        let pivot = r.pivot.unwrap_or(if legacy {
            BlockoutPivot::Center
        } else {
            BlockoutPivot::LowEdge
        });
        Blockout {
            shape: r.shape.map(BlockoutShape::from).unwrap_or_default(),
            pivot,
        }
    }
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
            BlockoutShape::DEFAULT_WALL,
            BlockoutShape::DEFAULT_PLATFORM,
            BlockoutShape::DEFAULT_PILLAR,
            BlockoutShape::Pillar {
                width: 0.8,
                depth: 0.8,
                height: 4.0,
                round: true,
            },
        ] {
            for pivot in BlockoutPivot::ALL {
                let b = Blockout { shape, pivot };
                let ron = ron::to_string(&b).unwrap();
                assert_eq!(ron::from_str::<Blockout>(&ron).unwrap(), b, "{ron}");
                let json = serde_json::to_value(b).unwrap();
                assert_eq!(serde_json::from_value::<Blockout>(json).unwrap(), b);
            }
        }
        // Missing fields fall back to the defaults.
        assert_eq!(
            ron::from_str::<Blockout>("()").unwrap(),
            Blockout::default()
        );
        assert_eq!(Blockout::default().pivot, BlockoutPivot::LowEdge);
        assert_eq!(BlockoutShape::DEFAULT_RAMP.name(), "ramp");
        assert_eq!(BlockoutShape::default().name(), "stairs");
        assert_eq!(BlockoutShape::DEFAULT_WINDOW_WALL.name(), "wall");
        assert_eq!(BlockoutShape::DEFAULT_PLATFORM.name(), "platform");
        assert!(!BlockoutShape::DEFAULT_PLATFORM.climbs());
        assert_eq!(BlockoutShape::DEFAULT_PILLAR.name(), "pillar");
        // A pillar written without `round` is square.
        let square: Blockout =
            ron::from_str("(shape: Pillar(width: 1.0, depth: 1.0, height: 2.0))").unwrap();
        assert!(matches!(
            square.shape,
            BlockoutShape::Pillar { round: false, .. }
        ));
    }

    #[test]
    fn old_stairs_and_ramps_load_with_their_size_and_centred_pivot() {
        let old: Blockout =
            ron::from_str("(shape: Stairs(steps: 4, rise: 0.2, run: 0.25, width: 3.0))").unwrap();
        assert_eq!(old.pivot, BlockoutPivot::Center);
        let BlockoutShape::Stairs {
            height,
            length,
            width,
            steps,
        } = old.shape
        else {
            panic!("{old:?}")
        };
        assert!((height - 0.8).abs() < 1e-6 && (length - 1.0).abs() < 1e-6);
        assert_eq!((width, steps), (3.0, 4));
        let ramp: Blockout = serde_json::from_value(serde_json::json!({"shape": {"Ramp": {
            "angle_degrees": 45.0, "length": 3.0, "width": 2.0, "thickness": 0.2}}}))
        .unwrap();
        assert_eq!(ramp.pivot, BlockoutPivot::Center);
        let BlockoutShape::Ramp { height, length, .. } = ramp.shape else {
            panic!("{ramp:?}")
        };
        assert!((height - 3.0).abs() < 1e-5 && length == 3.0);
        // New pieces without a pivot field get the low edge.
        let new: Blockout = serde_json::from_value(serde_json::json!({"shape": {"Ramp": {
            "height": 2.0, "length": 4.0, "width": 2.0}}}))
        .unwrap();
        assert_eq!(new.pivot, BlockoutPivot::LowEdge);
        assert_eq!(
            new.shape,
            BlockoutShape::Ramp {
                height: 2.0,
                length: 4.0,
                width: 2.0
            }
        );
        // Walls never were legacy: their pivot is the default.
        let wall: Blockout = ron::from_str(
            "(shape: Wall(length: 4.0, height: 3.0, thickness: 0.2, opening_width: 0.0, \
             opening_height: 0.0, sill: 0.0, offset: 0.0))",
        )
        .unwrap();
        assert_eq!(wall.pivot, BlockoutPivot::LowEdge);
    }

    #[test]
    fn stairs_derive_their_step_count_from_the_height() {
        let s = BlockoutShape::DEFAULT_STAIRS;
        assert_eq!(s.step_count(), 8);
        assert!((s.step_rise() - 0.15).abs() < 1e-6);
        assert!((s.step_run() - 0.3).abs() < 1e-6);
        let tall = BlockoutShape::Stairs {
            height: 2.0,
            length: 4.0,
            width: 2.0,
            steps: 0,
        };
        assert_eq!(tall.step_count(), 13);
        let fixed = BlockoutShape::Stairs {
            height: 2.0,
            length: 4.0,
            width: 2.0,
            steps: 5,
        };
        assert_eq!(fixed.step_count(), 5);
        assert!((fixed.step_rise() - 0.4).abs() < 1e-6);
        assert_eq!(auto_steps(f32::NAN), 1);
        assert_eq!(auto_steps(0.01), 1);
        assert_eq!(BlockoutShape::DEFAULT_RAMP.step_count(), 0);
    }

    #[test]
    fn the_default_door_lets_a_standard_character_through_with_headroom() {
        let BlockoutShape::Wall {
            opening_height,
            opening_width,
            sill,
            ..
        } = BlockoutShape::DEFAULT_DOOR_WALL
        else {
            unreachable!()
        };
        assert_eq!(sill, 0.0);
        // A 2 m capsule still has 30 cm to spare; a 1.8 m one half a metre.
        assert!(opening_height >= 2.0 + 0.25, "{opening_height}");
        assert!(opening_width >= 1.0, "{opening_width}");
    }
}
