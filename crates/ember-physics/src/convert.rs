//! Conversions between the engine's math types (`glam` re-exported by
//! `ember-core`) and rapier's (`glamx`, a different `glam` version). The two
//! are layout-identical but distinct types, so every value crossing the
//! boundary goes through these helpers.

use ember_core::glam::{Affine3A, Quat, Vec3};
use rapier3d::prelude as rp;

/// Engine vector → rapier vector.
pub(crate) fn to_rp(v: Vec3) -> rp::Vector {
    rp::Vector::new(v.x, v.y, v.z)
}

/// Rapier vector → engine vector.
pub(crate) fn from_rp(v: rp::Vector) -> Vec3 {
    Vec3::new(v.x, v.y, v.z)
}

/// Engine rotation → rapier rotation.
pub(crate) fn quat_to_rp(q: Quat) -> rp::Rotation {
    rp::Rotation::from_xyzw(q.x, q.y, q.z, q.w)
}

/// Rapier rotation → normalized engine rotation.
pub(crate) fn quat_from_rp(q: &rp::Rotation) -> Quat {
    Quat::from_xyzw(q.x, q.y, q.z, q.w).normalize()
}

/// A rapier pose from engine parts.
pub(crate) fn pose(translation: Vec3, rotation: Quat) -> rp::Pose {
    rp::Pose::from_parts(to_rp(translation), quat_to_rp(rotation))
}

/// The engine parts of a rapier pose.
pub(crate) fn pose_parts(p: &rp::Pose) -> (Vec3, Quat) {
    (from_rp(p.translation), quat_from_rp(&p.rotation))
}

/// A rigid affine transform from engine parts.
pub(crate) fn rigid(translation: Vec3, rotation: Quat) -> Affine3A {
    Affine3A::from_rotation_translation(rotation, translation)
}
