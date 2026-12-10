// Added for Ember: see third_party/README.md.
//! Position correction of deep contact penetrations (see
//! [`IntegrationParameters::num_position_iterations`]).
//!
//! The velocity solve corrects penetration through a bias velocity capped at
//! `max_corrective_velocity`, which keeps resting contacts soft and stable but takes many steps
//! to separate bodies spawned into each other: a pile dropped into one spot keeps all its
//! overlapping pairs (hundreds of thousands) for a dozen steps or more. Raising the cap
//! separates them sooner but throws bodies around, because the bias velocity stays in the
//! bodies once the overlap is gone. This pass moves the bodies of deeply penetrating contacts
//! apart directly, once per step after the velocity solve, like Jolt's position iterations:
//! poses change, velocities do not, so no energy is added. Where it corrects a contact, the
//! velocity bias of that contact is limited to the slop (see [`bias_depth`]).
//!
//! Each contact point is a Gauss-Seidel projection along the contact normal with the
//! constraint's own (step-constant) Jacobian: the separation is re-measured from the current
//! solver poses, the part deeper than the slop (clamped to `max_position_correction`) is scaled
//! by `position_correction_factor`, and the resulting impulse moves the bodies through their
//! inverse mass and inertia. Constraints are visited in the solver's color (or island-unit)
//! order, so the result is deterministic and independent of the number of threads.
//!
//! **Anchored bodies never move.** A body touching something the pass cannot move (fixed,
//! kinematic or sleeping bodies) is *anchored* for the step: its other contacts move only the
//! other body, and its contacts with immovable things keep their full velocity correction.
//! Without this, the bottom of a pile spawned onto the ground would be pushed down by
//! everything above it (one push per overlapping neighbor) and through the floor.

use core::sync::atomic::{AtomicBool, Ordering};

use crate::dynamics::IntegrationParameters;
use crate::dynamics::solver::solver_body::SolverBodies;
use crate::math::{Real, SIMD_WIDTH, SimdReal};
use crate::utils::{self, DotProduct, ScalarType};
use simba::simd::{SimdBool, SimdPartialOrd, SimdValue};

type SimdVector = <SimdReal as ScalarType>::Vector;
type SimdRotation = <SimdReal as ScalarType>::Rotation;

/// The per-point data the position pass needs, read from a contact constraint and its builder.
#[derive(Copy, Clone)]
pub(crate) struct PositionPoint {
    /// The contact point on the first body, in its (center-of-mass) local frame.
    pub local_p1: SimdVector,
    /// The contact point on the second body, in its (center-of-mass) local frame.
    pub local_p2: SimdVector,
    /// The base separation: `dist + (p1 - p2)·dir1` is the current one.
    pub dist: SimdReal,
    /// The normal's effective mass: zero on inactive points, which the pass skips.
    pub r: SimdReal,
    /// The first body's angular Jacobian.
    pub torque_dir1: SimdVector,
    /// The second body's angular Jacobian.
    pub torque_dir2: SimdVector,
    /// The first body's inverse inertia times its angular Jacobian.
    pub ii_torque_dir1: SimdVector,
    /// The second body's inverse inertia times its angular Jacobian.
    pub ii_torque_dir2: SimdVector,
}

/// Whether a side's body can move at all: a real solver body (not world-attached) with an
/// inverse mass (dynamic and awake).
fn can_move(id: u32, im: &SimdVector, lane: usize) -> bool {
    id != u32::MAX
        && (im.x.extract(lane) != 0.0 || im.y.extract(lane) != 0.0 || im.z.extract(lane) != 0.0)
}

/// Marks the bodies of a chunk that touch something immovable as anchored (see the module
/// docs). Called for every chunk during constraint generation; `anchored` has one flag per
/// solver body.
pub(crate) fn mark_anchors(
    anchored: &[AtomicBool],
    ids1: [u32; SIMD_WIDTH],
    ids2: [u32; SIMD_WIDTH],
    im1: &SimdVector,
    im2: &SimdVector,
) {
    let anchor = |id: u32| {
        if let Some(flag) = anchored.get(id as usize) {
            flag.store(true, Ordering::Relaxed);
        }
    };
    for lane in 0..SIMD_WIDTH {
        let move1 = can_move(ids1[lane], im1, lane);
        let move2 = can_move(ids2[lane], im2, lane);
        if move1 && !move2 {
            anchor(ids1[lane]);
        }
        if move2 && !move1 {
            anchor(ids2[lane]);
        }
    }
}

/// Per lane, 1 if the pass moves that side's body, else 0.
fn movable(anchored: &[AtomicBool], ids: [u32; SIMD_WIDTH], im: &SimdVector) -> SimdReal {
    SimdReal::from(array![|lane| {
        let id = ids[lane];
        let free = can_move(id, im, lane)
            && anchored
                .get(id as usize)
                .is_some_and(|flag| !flag.load(Ordering::Relaxed));
        free as u32 as Real
    }])
}

/// The deepest penetration the velocity bias of a chunk's lanes may correct: the slop on the
/// lanes the position pass corrects when it runs this step (`active`), unlimited elsewhere.
pub(crate) fn bias_depth(
    active: bool,
    params: &IntegrationParameters,
    anchored: &[AtomicBool],
    ids: [[u32; SIMD_WIDTH]; 2],
    im1: &SimdVector,
    im2: &SimdVector,
) -> SimdReal {
    let unlimited = SimdReal::splat(-Real::MAX);
    if !active {
        return unlimited;
    }
    let corrected = (movable(anchored, ids[0], im1) + movable(anchored, ids[1], im2))
        .simd_gt(SimdReal::splat(0.0));
    SimdReal::splat(-params.position_correction_slop()).select(corrected, unlimited)
}

/// The constants of a position iteration, derived once per step from the parameters.
#[derive(Copy, Clone)]
pub(crate) struct PositionCorrection<'a> {
    factor: SimdReal,
    slop: SimdReal,
    max_correction: SimdReal,
    anchored: &'a [AtomicBool],
}

impl<'a> PositionCorrection<'a> {
    pub fn new(params: &IntegrationParameters, anchored: &'a [AtomicBool]) -> Self {
        Self {
            factor: SimdReal::splat(params.position_correction_factor),
            slop: SimdReal::splat(params.position_correction_slop()),
            max_correction: SimdReal::splat(params.max_position_correction()),
            anchored,
        }
    }

    /// One position iteration over the points of one SIMD contact chunk.
    ///
    /// `ids` are the chunk's solver-body ids and `im1`/`im2` the bodies' inverse masses; sides
    /// the pass does not move (see [`movable`]) are never written.
    pub fn solve(
        &self,
        dir1: SimdVector,
        [im1, im2]: [SimdVector; 2],
        [ids1, ids2]: [[u32; SIMD_WIDTH]; 2],
        points: impl Iterator<Item = PositionPoint>,
        bodies: &mut SolverBodies,
    ) {
        let zero = SimdReal::splat(0.0);
        let move1 = movable(self.anchored, ids1, &im1);
        let move2 = movable(self.anchored, ids2, &im2);
        let moving1 = move1.simd_gt(zero).bitmask();
        let moving2 = move2.simd_gt(zero).bitmask();
        if moving1 | moving2 == 0 {
            return;
        }
        let mut pose1 = bodies.gather_transforms(ids1);
        let mut pose2 = bodies.gather_transforms(ids2);
        let lin1 = dir1.component_mul(&im1) * move1;
        let lin2 = dir1.component_mul(&im2) * move2;
        let lin_k = dir1.gdot(lin1 + lin2);
        // Bit `i`: lane `i` moved (only those lanes are written back).
        let mut moved = 0u64;
        for point in points {
            let ang1 = point.ii_torque_dir1 * move1;
            let ang2 = point.ii_torque_dir2 * move2;
            let k = lin_k + ang1.gdot(point.torque_dir1) + ang2.gdot(point.torque_dir2);
            // Inactive points (`r == 0`) and lanes with no movable side get no impulse.
            let inv_k = utils::simd_inv(k).select(point.r.simd_gt(zero), zero);
            let p1 = pose1.transform_point(point.local_p1);
            let p2 = pose2.transform_point(point.local_p2);
            let dist = point.dist + (p1 - p2).gdot(dir1);
            let depth = (-(dist + self.slop)).simd_clamp(zero, self.max_correction);
            let impulse = inv_k * depth * self.factor;
            let push = impulse.simd_gt(zero);
            let pushes = push.bitmask();
            if pushes == 0 {
                continue;
            }
            moved |= pushes;
            // Only the lanes that push change: renormalizing a lane's rotation for a zero
            // impulse is not an exact no-op, and whether another lane of the chunk pushes
            // depends on how the contacts were packed into chunks (the color and island-unit
            // layouts pack them differently, and the step picks its layout by thread count).
            pose1.translation =
                (pose1.translation + lin1 * impulse).select(push, pose1.translation);
            pose2.translation =
                (pose2.translation - lin2 * impulse).select(push, pose2.translation);
            pose1.rotation = rotate(pose1.rotation, ang1 * impulse).select(push, pose1.rotation);
            pose2.rotation = rotate(pose2.rotation, ang2 * impulse).select(push, pose2.rotation);
        }
        if moved != 0 {
            scatter(bodies, ids1, moved & moving1, &pose1);
            scatter(bodies, ids2, moved & moving2, &pose2);
        }
    }
}

/// `rotation` turned by the small world-space rotation vector `angle` (linearized, as the
/// solver's own position integration).
fn rotate(rotation: SimdRotation, angle: SimdVector) -> SimdRotation {
    let half = angle * SimdReal::splat(0.5);
    let turn = na::Quaternion::new(SimdReal::splat(1.0), half.x, half.y, half.z);
    na::UnitQuaternion::new_normalize(turn * rotation.into_inner())
}

/// Writes the `lanes` (a bit mask) of a SIMD transform back to the solver poses of `ids`.
fn scatter(
    bodies: &mut SolverBodies,
    ids: [u32; SIMD_WIDTH],
    lanes: u64,
    pose: &crate::dynamics::solver::solver_body::SolverTransform<SimdReal>,
) {
    let q = pose.rotation.as_ref();
    for (lane, id) in ids.iter().enumerate() {
        if lanes & (1 << lane) == 0 {
            continue;
        }
        let Some(out) = bodies.poses.get_mut(*id as usize) else {
            continue;
        };
        out.translation = crate::math::Vector::new(
            pose.translation.x.extract(lane),
            pose.translation.y.extract(lane),
            pose.translation.z.extract(lane),
        );
        out.rotation = crate::math::Rotation::from_xyzw(
            q.i.extract(lane),
            q.j.extract(lane),
            q.k.extract(lane),
            q.w.extract(lane),
        );
    }
}

/// Whether a chunk's deepest build-time separation calls for the position pass.
pub(crate) fn is_deep(min_dist: Real, params: &IntegrationParameters) -> bool {
    min_dist < -params.position_correction_slop()
}
