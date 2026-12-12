//! Inverse kinematics components: set up arms that reach, heads that look and feet that
//! stand on uneven ground without writing code (Unity's Animation Rigging constraints and
//! foot IK, Godot's `SkeletonIK3D`/`LookAtModifier3D`).
//!
//! **Where they go.** Bones of imported models are entities, so each component sits on the
//! bone it moves: [`TwoBoneIk`] and [`FootIk`] on the *end* of a two-bone chain (a hand or a
//! foot; its parent is the elbow or knee, its grandparent the shoulder or hip) and
//! [`LookAtIk`] on the bone that aims (a head, an eye, a turret's barrel). Nothing else has
//! to be named: the chain is the hierarchy.
//!
//! **When they run.** The runtime solves them every frame in play mode after the animators
//! wrote their poses and before `on_late_update` (see `ember_runtime::ik`), so they adjust
//! the animation instead of fighting it, and scripts can still override the result late.
//! Weights blend between the animated pose (0) and the solved one (1).
//!
//! **References.** Targets and poles are entity references, remapped like joint targets
//! when a prefab is instantiated or entities are copied. A target can also be a world
//! position (`target_position`, used when there is no target entity) so a script can aim
//! without a helper entity. All values are clamped where they are used; garbage leaves the
//! animated pose alone.

use glam::Vec3;
use serde::{Deserialize, Serialize};

use crate::id::EntityId;

/// Most bones a [`LookAtIk`] spreads its turn over.
pub const MAX_LOOK_AT_CHAIN: u32 = 8;

/// Clamps a weight to `0..=1` (non-finite: 0).
fn weight01(w: f32) -> f32 {
    if w.is_finite() {
        w.clamp(0.0, 1.0)
    } else {
        0.0
    }
}

/// Reaches the end of a two-bone chain (this entity, its parent and grandparent: wrist,
/// elbow and shoulder, or ankle, knee and hip) for a target.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct TwoBoneIk {
    /// 0 = the animated pose, 1 = on target.
    pub weight: f32,
    /// The entity to reach for.
    pub target: EntityId,
    /// The world position to reach for when there is no target entity (scripts set it with
    /// `set_ik_target`); none and no target entity: the chain is left alone.
    pub target_position: Option<Vec3>,
    /// An entity the middle joint points towards (a marker in front of the knee or behind
    /// the elbow); none keeps the bend of the animated pose.
    pub pole: EntityId,
    /// Also turn this bone to the target entity's rotation (hands on a steering wheel or a
    /// rifle grip).
    pub match_target_rotation: bool,
}

impl Default for TwoBoneIk {
    fn default() -> Self {
        Self {
            weight: 1.0,
            target: EntityId::INVALID,
            target_position: None,
            pole: EntityId::INVALID,
            match_target_rotation: false,
        }
    }
}

impl TwoBoneIk {
    /// `weight` in `0..=1`.
    #[must_use]
    pub fn weight_clamped(&self) -> f32 {
        weight01(self.weight)
    }
}

/// A bone's local axis.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum AimAxis {
    /// +X.
    PosX,
    /// -X.
    NegX,
    /// +Y.
    PosY,
    /// -Y.
    NegY,
    /// +Z (the forward of glTF characters).
    #[default]
    PosZ,
    /// -Z (the forward of cameras, lights and Ember entities).
    NegZ,
}

impl AimAxis {
    /// Every axis, in menu order.
    pub const ALL: [Self; 6] = [
        Self::PosZ,
        Self::NegZ,
        Self::PosX,
        Self::NegX,
        Self::PosY,
        Self::NegY,
    ];

    /// The axis as a unit vector.
    #[must_use]
    pub fn vector(self) -> Vec3 {
        match self {
            Self::PosX => Vec3::X,
            Self::NegX => Vec3::NEG_X,
            Self::PosY => Vec3::Y,
            Self::NegY => Vec3::NEG_Y,
            Self::PosZ => Vec3::Z,
            Self::NegZ => Vec3::NEG_Z,
        }
    }

    /// Menu label.
    #[must_use]
    pub fn label(self) -> &'static str {
        match self {
            Self::PosX => "+X",
            Self::NegX => "-X",
            Self::PosY => "+Y",
            Self::NegY => "-Y",
            Self::PosZ => "+Z (glTF forward)",
            Self::NegZ => "-Z (Ember forward)",
        }
    }
}

/// Turns this bone (a head, an eye, a turret) so its aim axis points at a target, within
/// a cone, optionally spreading the turn over its parents (neck and spine).
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct LookAtIk {
    /// 0 = the animated pose, 1 = fully turned (within `max_angle`).
    pub weight: f32,
    /// The entity to look at.
    pub target: EntityId,
    /// The world position to look at when there is no target entity.
    pub target_position: Option<Vec3>,
    /// The bone's local axis that should point at the target.
    pub aim_axis: AimAxis,
    /// Largest turn away from the animated direction (degrees, 0–180).
    pub max_angle: f32,
    /// Bones sharing the turn, counting this one: 1 turns only this bone, 3 turns it, its
    /// parent and grandparent (head, neck, chest) a third each.
    pub chain: u32,
}

impl Default for LookAtIk {
    fn default() -> Self {
        Self {
            weight: 1.0,
            target: EntityId::INVALID,
            target_position: None,
            aim_axis: AimAxis::PosZ,
            max_angle: 70.0,
            chain: 1,
        }
    }
}

impl LookAtIk {
    /// `weight` in `0..=1`.
    #[must_use]
    pub fn weight_clamped(&self) -> f32 {
        weight01(self.weight)
    }

    /// `max_angle` in radians, `0..=π`.
    #[must_use]
    pub fn max_angle_radians(&self) -> f32 {
        let deg = if self.max_angle.is_finite() {
            self.max_angle.clamp(0.0, 180.0)
        } else {
            70.0
        };
        deg.to_radians()
    }

    /// `chain` in `1..=MAX_LOOK_AT_CHAIN`.
    #[must_use]
    pub fn chain_clamped(&self) -> u32 {
        self.chain.clamp(1, MAX_LOOK_AT_CHAIN)
    }
}

/// Plants this foot on the ground under it: a ray cast down through the animated foot finds
/// the physics colliders below, and the two-bone leg (ankle, knee, hip) bends so the foot
/// rises onto steps and reaches down into dips by as much as the ground differs from the
/// flat floor the animation was made on (the character's origin, where its Animator is).
/// With a `pelvis`, the hips lower so the lower foot can reach.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct FootIk {
    /// 0 = the animated pose, 1 = fully planted.
    pub weight: f32,
    /// How far above the animated foot the ray starts (m): the highest step the foot
    /// climbs onto.
    pub ray_height: f32,
    /// How far below the animated foot the ray reaches (m): the deepest dip it steps into.
    pub ray_depth: f32,
    /// Physics layers the ray hits (the character's own colliders never count).
    pub layers: u32,
    /// Tilt the foot onto the slope under it.
    pub align_to_ground: bool,
    /// Steepest slope the foot tilts onto (degrees).
    pub max_slope: f32,
    /// The hip bone to lower when this foot has to reach down (shared by both feet: the
    /// lowest one decides); none keeps the hips where the animation has them.
    pub pelvis: EntityId,
    /// How fast the foot and hips follow the ground (1/s; 0 = at once). Smooths steps.
    pub speed: f32,
}

impl Default for FootIk {
    fn default() -> Self {
        Self {
            weight: 1.0,
            ray_height: 0.5,
            ray_depth: 0.5,
            layers: crate::physics::ALL_LAYERS,
            align_to_ground: true,
            max_slope: 45.0,
            pelvis: EntityId::INVALID,
            speed: 12.0,
        }
    }
}

impl FootIk {
    /// `weight` in `0..=1`.
    #[must_use]
    pub fn weight_clamped(&self) -> f32 {
        weight01(self.weight)
    }

    /// `(ray_height, ray_depth)`, each in `0..=10` metres.
    #[must_use]
    pub fn ray_clamped(&self) -> (f32, f32) {
        let c = |v: f32, d: f32| if v.is_finite() { v.clamp(0.0, 10.0) } else { d };
        (c(self.ray_height, 0.5), c(self.ray_depth, 0.5))
    }

    /// `max_slope` in radians, `0..=π/2`.
    #[must_use]
    pub fn max_slope_radians(&self) -> f32 {
        let deg = if self.max_slope.is_finite() {
            self.max_slope.clamp(0.0, 90.0)
        } else {
            45.0
        };
        deg.to_radians()
    }

    /// The share of the remaining distance to the ground covered in `dt` seconds:
    /// `1 - exp(-speed·dt)`, or 1 for a speed of 0 (at once).
    #[must_use]
    pub fn follow(&self, dt: f32) -> f32 {
        let speed = if self.speed.is_finite() {
            self.speed.clamp(0.0, 1000.0)
        } else {
            0.0
        };
        if speed == 0.0 || !dt.is_finite() {
            return 1.0;
        }
        1.0 - (-speed * dt.max(0.0)).exp()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn defaults_are_neutral_and_old_scenes_load() {
        let t = TwoBoneIk::default();
        assert!(!t.target.is_valid() && t.target_position.is_none());
        assert_eq!(t.weight_clamped(), 1.0);
        let l: LookAtIk = ron::from_str("(weight: 0.5)").unwrap();
        assert_eq!(l.aim_axis, AimAxis::PosZ);
        assert_eq!(l.chain_clamped(), 1);
        let f: FootIk = ron::from_str("()").unwrap();
        assert_eq!(f, FootIk::default());
        let text = ron::to_string(&TwoBoneIk {
            target_position: Some(Vec3::ONE),
            ..TwoBoneIk::default()
        })
        .unwrap();
        let back: TwoBoneIk = ron::from_str(&text).unwrap();
        assert_eq!(back.target_position, Some(Vec3::ONE));
    }

    #[test]
    fn copies_aim_at_their_own_targets() {
        let mut w = crate::World::new();
        let arm = w.spawn_named("Arm");
        let hand = w.spawn_named("Hand");
        let goal = w.spawn_named("Goal");
        w.set_parent(hand, Some(arm)).unwrap();
        w.set_parent(goal, Some(arm)).unwrap();
        w.insert(
            hand,
            TwoBoneIk {
                target: goal,
                pole: goal,
                ..TwoBoneIk::default()
            },
        )
        .unwrap();
        w.insert(
            hand,
            LookAtIk {
                target: goal,
                ..LookAtIk::default()
            },
        )
        .unwrap();
        w.insert(
            hand,
            FootIk {
                pelvis: arm,
                ..FootIk::default()
            },
        )
        .unwrap();
        let copy = w.duplicate(arm).unwrap();
        let kids = w.children(copy);
        let by_name = |n: &str| *kids.iter().find(|&&k| w.name(k) == n).unwrap();
        let (hand2, goal2) = (by_name("Hand"), by_name("Goal"));
        let ik = *w.get::<TwoBoneIk>(hand2).unwrap();
        assert_eq!((ik.target, ik.pole), (goal2, goal2));
        assert_eq!(w.get::<LookAtIk>(hand2).unwrap().target, goal2);
        assert_eq!(w.get::<FootIk>(hand2).unwrap().pelvis, copy);
        assert_eq!(w.get::<TwoBoneIk>(hand).unwrap().target, goal);
    }

    #[test]
    fn settings_are_clamped() {
        let l = LookAtIk {
            weight: f32::NAN,
            max_angle: 500.0,
            chain: 99,
            ..LookAtIk::default()
        };
        assert_eq!(l.weight_clamped(), 0.0);
        assert!((l.max_angle_radians() - std::f32::consts::PI).abs() < 1e-6);
        assert_eq!(l.chain_clamped(), MAX_LOOK_AT_CHAIN);
        let f = FootIk {
            ray_height: f32::INFINITY,
            ray_depth: -2.0,
            max_slope: 200.0,
            speed: 0.0,
            ..FootIk::default()
        };
        assert_eq!(f.ray_clamped(), (0.5, 0.0));
        assert!((f.max_slope_radians() - std::f32::consts::FRAC_PI_2).abs() < 1e-6);
        assert_eq!(f.follow(0.016), 1.0, "speed 0 snaps");
        let smooth = FootIk::default().follow(1.0 / 60.0);
        assert!(smooth > 0.0 && smooth < 1.0);
        for a in AimAxis::ALL {
            assert!((a.vector().length() - 1.0).abs() < 1e-6);
            assert!(!a.label().is_empty());
        }
    }
}
