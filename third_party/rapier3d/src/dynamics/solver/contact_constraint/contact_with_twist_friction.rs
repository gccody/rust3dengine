// Modified for Ember: see third_party/README.md.
//! Contact constraints with the twist-friction model (`FrictionModel::Simplified`): one
//! non-penetration row per contact point, plus one central-friction 2×2 block and one twist row
//! per manifold.
//!
//! Ember: a SIMD chunk of these constraints is spread over five arrays (see
//! [`TwistConstraints`]) by how the solver's passes use them. In a pile-up the constraints are
//! far larger than the caches and the passes sweep them from memory about sixteen times a step,
//! so the step's time follows the bytes each pass reads and writes back:
//!
//! * [`ContactWithTwistFriction`]: the bodies, the normal and the normal rows' Jacobians and
//!   effective masses. Every pass reads it; only `generate` writes it.
//! * [`TwistFrictionPart`]: the friction rows' directions, Jacobians and effective masses. The
//!   passes that solve or warm-start friction read it; only `generate` writes it.
//! * [`TwistSolveState`]: the rhs (written once per substep) and the impulses (written by every
//!   solve), the only bytes a solve pass dirties.
//! * [`ContactWithTwistFrictionBuilder`]: the body-local anchors the substep updates and the
//!   position pass recompute the separations from. Read-only after `generate`.
//! * [`TwistColdPart`]: what only the substep updates, the restitution pass and the impulse
//!   writeback touch (the impulses banked over the substeps, the unbiased tangent rhs, the
//!   restitution seeds, the manifold addresses).
//!
//! The biased solve passes (a third of the sweeps) read only the first array and write only the
//! state, so they move about a third of what the single struct cost them, and the clean arrays
//! are never written back to memory during the solve.

#[cfg(feature = "dim3")]
use super::position_correction::{PositionCorrection, PositionPoint};
use super::{
    ContactConstraintNormalPartSlim, ContactConstraintTangentPartSlim, NormalPointState,
    TangentState, twist_part,
};
use crate::alloc_prelude::*;
#[cfg(feature = "block-solver")]
use crate::dynamics::solver::contact_constraint::BLOCK_SOLVER_MIN_CONDITION;
use crate::dynamics::solver::manifold_store::ManifoldStore;
use crate::dynamics::solver::reset_buffer_reusing;
use crate::dynamics::solver::solver_body::{SolverBodies, SolverTransform};
use crate::dynamics::solver::solver_contact_graph::ContactRef;
use crate::dynamics::{IntegrationParameters, MultibodyJointSet, RigidBodySet};
use crate::geometry::{ContactManifold, SimdSolverContact};
use crate::math::{DIM, MAX_MANIFOLD_POINTS, Real, SIMD_WIDTH, SimdReal, TangentImpulse};
use crate::utils::{self, AngularInertiaOps, CrossProduct, DotProduct, ScalarType, SimdLength};
use num::Zero;
use simba::simd::{SimdBool, SimdPartialOrd, SimdValue};

type SimdVector = <SimdReal as ScalarType>::Vector;
type SimdAngInertia = <SimdReal as ScalarType>::AngInertia;

/// One contact point's anchors, from which the substep updates and the position pass
/// recompute its separation.
#[derive(Copy, Clone, Debug)]
pub(crate) struct TwistContactPointInfos {
    // This is different from the Coulomb version because it doesn’t
    // have the `tangent_vel` per-contact here.
    pub local_p1: SimdVector,
    pub local_p2: SimdVector,
    pub dist: SimdReal,
}

/*
 * FIXME: this involves a lot of duplicate code wrt. the contact with coulomb friction.
 *        Find a way to refactor so we can at least share the code for the ristution part.
 */
/// The body-local anchors of a chunk's points and friction centers (see the module docs).
#[derive(Copy, Clone, Debug)]
pub(crate) struct ContactWithTwistFrictionBuilder {
    local_friction_center1: SimdVector,
    local_friction_center2: SimdVector,
    infos: [TwistContactPointInfos; MAX_MANIFOLD_POINTS],
    // Ember: upstream also kept the contact normal in the first body's frame, the
    // restitution coefficient and a tangent velocity here. Nothing read the first two, and
    // `generate` never wrote the tangent velocity (always zero: the zero-filled buffer), so
    // they are gone; the substep updates move no contact point along the tangent velocity, as
    // before. The restitution seeds are in `TwistColdPart`.
}

/// What every solve pass reads of a chunk and only `generate` writes (see the module docs).
/// The solver-body ids come first so that a chunk with fewer than four points reads one
/// contiguous range.
#[derive(Copy, Clone, Debug)]
#[repr(C)]
pub(crate) struct ContactWithTwistFriction {
    pub solver_vel1: [u32; SIMD_WIDTH],
    pub solver_vel2: [u32; SIMD_WIDTH],
    pub num_contacts: u8,
    pub dir1: SimdVector, // Non-penetration force direction for the first body.
    pub im1: SimdVector,
    pub im2: SimdVector,
    // World inverse inertia of both bodies, used to recompute the angular
    // jacobians from the stored lever arms at each use (cheaper than streaming
    // the precomputed jacobians from memory).
    pub ii1: SimdAngInertia,
    pub ii2: SimdAngInertia,
    pub normal_part: [ContactConstraintNormalPartSlim; MAX_MANIFOLD_POINTS],
}

/// A chunk's friction rows: read by the passes that solve or warm-start friction, written
/// only by `generate` (see the module docs).
#[derive(Copy, Clone, Debug)]
#[repr(C)]
pub(crate) struct TwistFrictionPart {
    pub tangent1: SimdVector, // One of the friction force directions.
    /// The friction coefficient.
    pub limit: SimdReal,
    // The twist friction model emulates coulomb with only one tangent
    // constraint + one twist constraint per manifold.
    pub tangent_part: ContactConstraintTangentPartSlim,
    /// The effective mass of the twist constraint (angular-only, about the normal), which
    /// compensates the lack of angular resistance on the tangent plane. Unset with one point.
    pub twist_r: SimdReal,
    // Distances between the friction center and the contact point.
    pub twist_dists: [SimdReal; MAX_MANIFOLD_POINTS],
}

/// What the solve passes write of a chunk: the softness and the rows' rhs (once per substep)
/// and impulses (every solve). See the module docs.
#[derive(Copy, Clone, Debug)]
#[repr(C)]
pub(crate) struct TwistSolveState {
    pub cfm_factor: SimdReal,
    pub normal: [NormalPointState; MAX_MANIFOLD_POINTS],
    pub tangent: TangentState,
    pub twist_impulse: SimdReal,
}

/// What only the substep updates, the restitution pass and the impulse writeback touch of a
/// chunk (see the module docs).
#[derive(Copy, Clone, Debug)]
#[repr(C)]
pub(crate) struct TwistColdPart {
    /// Per row, the sum of the impulses the previous substeps ended on (the step's total
    /// impulse is this plus the row's current impulse).
    pub normal_accumulator: [SimdReal; MAX_MANIFOLD_POINTS],
    pub tangent_accumulator: na::Vector2<SimdReal>,
    pub twist_accumulator: SimdReal,
    /// The tangent rows' rhs without the position bias (the contacts' tangent velocity).
    pub tangent_rhs_wo_bias: [SimdReal; 2],
    /// Per point, `restitution * approach velocity` of an approaching bouncy contact (zero
    /// otherwise), applied once after the substeps (see `apply_restitution`).
    pub restitution_seed: [SimdReal; MAX_MANIFOLD_POINTS],
    pub manifold_id: [ContactRef; SIMD_WIDTH],
    pub manifold_contact_id: [[u8; SIMD_WIDTH]; MAX_MANIFOLD_POINTS],
}

/// The twist-friction contact chunks of a step, one entry per chunk in each array (see the
/// module docs for why they are split).
#[derive(Default)]
pub(crate) struct TwistConstraints {
    hot: Vec<ContactWithTwistFriction>,
    friction: Vec<TwistFrictionPart>,
    state: Vec<TwistSolveState>,
    builders: Vec<ContactWithTwistFrictionBuilder>,
    cold: Vec<TwistColdPart>,
}

impl TwistConstraints {
    /// Resizes every array to `len` chunks. Grown entries are zeroed, kept ones keep their
    /// stale values: `generate` writes everything the passes read before they read it.
    ///
    /// # Safety
    /// All-zero bytes must be a valid value of every part (they are plain SIMD floats and
    /// integers).
    pub unsafe fn reset(&mut self, len: usize) {
        unsafe {
            reset_buffer_reusing(&mut self.hot, len);
            reset_buffer_reusing(&mut self.friction, len);
            reset_buffer_reusing(&mut self.state, len);
            reset_buffer_reusing(&mut self.builders, len);
            reset_buffer_reusing(&mut self.cold, len);
        }
    }

    /// Raw access to the chunks for the solver's workers.
    pub fn ptrs(&mut self) -> TwistPtrs {
        TwistPtrs {
            hot: self.hot.as_mut_ptr(),
            friction: self.friction.as_mut_ptr(),
            state: self.state.as_mut_ptr(),
            builders: self.builders.as_mut_ptr(),
            cold: self.cold.as_mut_ptr(),
        }
    }

    /// Chunk `index`.
    #[cfg(test)]
    pub fn chunk(&mut self, index: usize) -> TwistChunk<'_> {
        assert!(index < self.hot.len());
        // SAFETY: in bounds, and `&mut self` excludes every other reference.
        unsafe { self.ptrs().chunk(index) }
    }
}

/// Raw pointers to the arrays of a [`TwistConstraints`], shared by the solver's workers.
#[derive(Copy, Clone)]
pub(crate) struct TwistPtrs {
    hot: *mut ContactWithTwistFriction,
    friction: *mut TwistFrictionPart,
    state: *mut TwistSolveState,
    builders: *mut ContactWithTwistFrictionBuilder,
    cold: *mut TwistColdPart,
}

impl TwistPtrs {
    /// Chunk `index`.
    ///
    /// # Safety
    /// `index` is below the arrays' length, they are not resized while the chunk lives, and
    /// no other reference to this chunk exists meanwhile.
    #[inline]
    pub unsafe fn chunk<'a>(self, index: usize) -> TwistChunk<'a> {
        unsafe {
            TwistChunk {
                hot: &mut *self.hot.add(index),
                friction: &mut *self.friction.add(index),
                state: &mut *self.state.add(index),
                builder: &mut *self.builders.add(index),
                cold: &mut *self.cold.add(index),
            }
        }
    }

    /// The manifold addresses of chunk `index`.
    ///
    /// # Safety
    /// As [`Self::chunk`], except that other shared references may exist.
    #[inline]
    pub unsafe fn manifold_ids(self, index: usize) -> [ContactRef; SIMD_WIDTH] {
        unsafe { (*self.cold.add(index)).manifold_id }
    }
}

/// One chunk of four lanes of twist-friction contacts, through its entries in the arrays of
/// [`TwistConstraints`]. A pass touches only the parts it uses: creating the references
/// reads nothing.
#[derive(Debug)]
pub(crate) struct TwistChunk<'a> {
    pub hot: &'a mut ContactWithTwistFriction,
    pub friction: &'a mut TwistFrictionPart,
    pub state: &'a mut TwistSolveState,
    pub builder: &'a mut ContactWithTwistFrictionBuilder,
    pub cold: &'a mut TwistColdPart,
}

impl TwistChunk<'_> {
    /// Builds the chunk from the manifolds of its lanes and returns the deepest build-time
    /// separation (for the position pass's gate).
    pub fn generate(
        &mut self,
        manifold_id: [ContactRef; SIMD_WIDTH],
        manifolds: [&ContactManifold; SIMD_WIDTH],
        bodies: &RigidBodySet,
        solver_bodies: &SolverBodies,
    ) -> Real {
        let TwistChunk {
            hot,
            friction: out_friction,
            state,
            builder,
            cold,
        } = self;
        // The solver-body ids were stamped on the manifolds by the narrow-phase's
        // solver-graph maintenance (`u32::MAX` for world-attached sides: fixed bodies, or a
        // frontier pair's sleeping body acting as a world-attached wall), so the rigid-body
        // set is never read here.
        let _ = bodies;
        let ids1: [u32; SIMD_WIDTH] = array![|ii| if manifolds[ii].data.relative_dominance <= 0
            && !manifold_id[ii].is_padding()
        {
            manifolds[ii].data.solver_body_ids[0]
        } else {
            u32::MAX
        }];
        let ids2: [u32; SIMD_WIDTH] = array![|ii| if manifolds[ii].data.relative_dominance >= 0
            && !manifold_id[ii].is_padding()
        {
            manifolds[ii].data.solver_body_ids[1]
        } else {
            u32::MAX
        }];

        // Optional guard: validate the solver-body ids once here, before the
        // unchecked SIMD gathers below (and every per-iteration gather that
        // reuses them). See `SolverBodies::assert_ids_in_range`.
        #[cfg(feature = "solver-bounds-checks")]
        {
            solver_bodies.assert_ids_in_range(ids1);
            solver_bodies.assert_ids_in_range(ids2);
        }

        let vels1 = solver_bodies.gather_vels(ids1);
        let poses1 = solver_bodies.gather_poses(ids1);
        let vels2 = solver_bodies.gather_vels(ids2);
        let poses2 = solver_bodies.gather_poses(ids2);

        let world_com1 = poses1.translation;
        let world_com2 = poses2.translation;

        // TODO PERF: implement SIMD gather
        let force_dir1 = -SimdVector::from(gather![|ii| manifolds[ii].data.normal.into()]);
        // Per-lane active-contact counts (color-only buckets: lanes of a chunk
        // may disagree; see the coulomb twin for the inert-slot encoding).
        let counts: [usize; SIMD_WIDTH] = array![|ii| manifolds[ii]
            .data
            .num_active_contacts()
            .min(MAX_MANIFOLD_POINTS)];
        // Optional guard (see the coulomb twin): the unchecked point gather relies
        // on every lane's count being > 0; a zero means a stale `ContactRef`
        // resolved to a non-active manifold (solver contact graph corruption).
        #[cfg(feature = "solver-bounds-checks")]
        for (ii, &c) in counts.iter().enumerate() {
            assert!(
                c > 0,
                "solver contact chunk lane {ii} resolved to a manifold with no \
                 active contacts — solver contact graph corruption"
            );
        }
        let num_points = counts.iter().copied().max().unwrap_or(1).max(1);
        // Per-lane counts as a wide value for the unconditional `active` selects
        // (no count-uniform fast path — one branchless code path; the selects
        // pass every value through on count-uniform chunks).
        let counts_simd = SimdReal::from(array![|ii| counts[ii] as Real]);

        let tangents1 = super::compute_tangent_contact_directions::<SimdReal>(
            &force_dir1,
            &vels1.linear,
            &vels2.linear,
        );

        // Friction/restitution are per-manifold (see `ContactManifoldData`).
        let friction = SimdReal::from(array![|ii| manifolds[ii].data.friction]);
        let restitution = SimdReal::from(array![|ii| manifolds[ii].data.restitution]);

        let manifold_points = array![|ii| &manifolds[ii].data.solver_contacts[..counts[ii]]];

        // Per-manifold averages (friction center, warm starts, tangent
        // velocity) weigh each lane by ITS point count, with inactive slots
        // contributing nothing.
        let inv_num_points: [Real; SIMD_WIDTH] = array![|ii| 1.0 / counts[ii] as Real];

        hot.dir1 = force_dir1;
        hot.im1 = poses1.im;
        hot.im2 = poses2.im;
        hot.ii1 = poses1.ii;
        hot.ii2 = poses2.ii;
        hot.solver_vel1 = ids1;
        hot.solver_vel2 = ids2;
        hot.num_contacts = num_points as u8;
        cold.manifold_id = manifold_id;
        out_friction.tangent1 = tangents1[0];
        out_friction.limit = friction;

        let mut friction_center = Default::default();
        let mut friction_center2: SimdVector = Default::default();
        let mut twist_warmstart = SimdReal::zero();
        let mut tangent_warmstart = Default::default();
        let mut tangent_vel: SimdVector = Default::default();
        // The reconstructed world points, reused by the twist-distance loop below.
        let mut points: [SimdVector; MAX_MANIFOLD_POINTS] =
            [Default::default(); MAX_MANIFOLD_POINTS];

        // The deepest build-time separation, returned for the position pass's gate.
        let mut min_dist = SimdReal::splat(Real::MAX);
        for k in 0..num_points {
            // Per-(point, lane) averaging weight: `1/count` for the lane's own points, zero
            // beyond — inactive slots must not feed the per-manifold averages, and unlike the
            // constraint fields this can't be fixed up post-accumulation, so it stays in the loop.
            let weight = SimdReal::from(array![|ii| if k < counts[ii] {
                inv_num_points[ii]
            } else {
                0.0
            }]);
            // Lanes with fewer than `k + 1` active contacts gather their last
            // point instead (finite garbage) and are neutralized by the `active`
            // selects below (zero effective mass / warm-start ⇒ exact no-op).
            let active = counts_simd.simd_gt(SimdReal::splat(k as Real));
            let ks = array![|ii| k.min(counts[ii] - 1)];
            // SAFETY: `ks[ii] < counts[ii]` by construction.
            let solver_contact =
                unsafe { SimdSolverContact::gather_unchecked(&manifold_points, ks) };

            // Warm-start impulses and contact newness read straight off the manifold points
            // (not duplicated on the solver contacts): a zero `impulse` means the contact never
            // bore a load, exactly what the emission-time is-new bit encoded.
            let cids = solver_contact.contact_indices();
            let pt_data = |ii: usize| &manifolds[ii].points[cids[ii] as usize].data;
            let warmstart_impulse = SimdReal::from(gather![|ii| pt_data(ii).warmstart_impulse]);
            // The friction warm-start is stored as a world-space vector and projected onto the
            // CURRENT tangent basis: reusing raw components silently rotates the
            // friction force whenever the basis changes with a regenerated manifold's normal.
            let warmstart_tangent_impulse = {
                let w = SimdVector::from(gather![|ii| pt_data(ii).warmstart_tangent_world.into()]);
                TangentImpulse::new(w.gdot(tangents1[0]), w.gdot(tangents1[1]))
            };
            let warmstart_twist_impulse =
                SimdReal::from(gather![|ii| pt_data(ii).warmstart_twist_impulse]);
            let is_new = SimdReal::from(gather![|ii| (pt_data(ii).impulse == 0.0) as u32 as Real]);
            let is_bouncy = crate::geometry::is_bouncy_simd(restitution, is_new);

            // Reconstruct the world contact points and separation from the body-local anchors
            // and solver poses (a world-attached side gathers the identity pose, so its anchor
            // passes through). Recycled contacts are updated here, not per frame by the narrow phase.
            let p1 = poses1.transform_point(solver_contact.anchor1);
            let p2 = poses2.transform_point(solver_contact.anchor2);
            let dist = (p1 - p2).gdot(force_dir1);
            min_dist = min_dist.simd_min(dist);

            // World-space lever arms frozen at the pair's last full narrow-phase
            // update (anchor freezing, see `ContactData::solver_dp1`),
            // NOT re-derived per step: time-invariance stabilizes large stacks.
            let dp1 = SimdVector::from(gather![|ii| pt_data(ii).solver_dp1.into()]);
            let dp2 = SimdVector::from(gather![|ii| pt_data(ii).solver_dp2.into()]);

            // Each body's frozen contact point, riding its own rigid motion.
            let point = world_com1 + dp1;
            points[k] = point;

            friction_center += point * weight;
            friction_center2 += (world_com2 + dp2) * weight;

            let vel1 = vels1.linear + vels1.angular.gcross(dp1);
            let vel2 = vels2.linear + vels2.angular.gcross(dp2);

            twist_warmstart += warmstart_twist_impulse * weight;
            tangent_warmstart += warmstart_tangent_impulse * weight;
            tangent_vel += solver_contact.tangent_velocity * weight;

            // `u8::MAX` marks an inactive slot: the impulse writeback skips it.
            cold.manifold_contact_id[k] = array![|ii| if k < counts[ii] {
                cids[ii] as u8
            } else {
                u8::MAX
            }];

            // Normal part.
            {
                let torque_dir1 = dp1.gcross(force_dir1);
                let torque_dir2 = dp2.gcross(-force_dir1);
                let ii_torque_dir1 = poses1.ii.transform_vector(torque_dir1);
                let ii_torque_dir2 = poses2.ii.transform_vector(torque_dir2);

                let imsum = poses1.im + poses2.im;
                let projected_mass = utils::simd_inv(
                    force_dir1.gdot(imsum.component_mul(&force_dir1))
                        + ii_torque_dir1.gdot(torque_dir1)
                        + ii_torque_dir2.gdot(torque_dir2),
                );

                let projected_velocity = (vel1 - vel2).gdot(force_dir1);
                cold.restitution_seed[k] = is_bouncy * restitution * projected_velocity;

                let part = &mut hot.normal_part[k];
                part.torque_dir1 = torque_dir1;
                part.torque_dir2 = torque_dir2;
                // Inactive slots: zero warm-start impulse and effective mass ⇒
                // the scalar normal solve is an exact no-op.
                part.r = projected_mass.select(active, SimdReal::zero());
                let impulse = warmstart_impulse.select(active, SimdReal::zero());
                state.normal[k].impulse = impulse;
                // Minus the warm-start impulse, so the first substep's `update` cancels it when
                // it folds `impulse` in: that value belongs to the previous step (see the
                // coulomb-friction `generate`).
                cold.normal_accumulator[k] = -impulse;
            }

            // Builder: substep anchors are the frozen per-body arms (fixed-anchor
            // separation tracking); `dist` is rebased so the substep
            // tracking `info.dist + (p1 - p2)·n` is a delta from build-time poses.
            builder.infos[k].local_p1 = poses1.inverse_transform_point(point);
            builder.infos[k].local_p2 = poses2.inverse_transform_point(world_com2 + dp2);
            builder.infos[k].dist = dist - (point - (world_com2 + dp2)).gdot(force_dir1);
        }

        /*
         * Tangent/twist part
         */
        state.tangent.impulse = tangent_warmstart;
        cold.tangent_accumulator = -tangent_warmstart;
        // The twist part only acts on lanes with more than one point (a single point offers no
        // lever arm): zero the warm-start of single-point lanes so a lane whose count just
        // dropped to one can't kick with its stale stored twist impulse.
        state.twist_impulse =
            twist_warmstart.select(counts_simd.simd_gt(SimdReal::splat(1.0)), SimdReal::zero());
        cold.twist_accumulator = -state.twist_impulse;

        builder.local_friction_center1 = poses1.inverse_transform_point(friction_center);
        builder.local_friction_center2 = poses2.inverse_transform_point(friction_center2);

        let dp1 = friction_center - world_com1;
        let dp2 = friction_center2 - world_com2;

        // Twist part. It has no effect when there is only one point.
        if num_points > 1 {
            let mut twist_dists = [SimdReal::zero(); MAX_MANIFOLD_POINTS];
            for (k, point) in points.iter().enumerate().take(num_points) {
                // Inactive slots contribute no twist lever arm.
                let active = counts_simd.simd_gt(SimdReal::splat(k as Real));
                twist_dists[k] = (friction_center - *point)
                    .simd_length()
                    .select(active, SimdReal::zero());
            }

            let ii_twist_dir1 = poses1.ii.transform_vector(force_dir1);
            let ii_twist_dir2 = poses2.ii.transform_vector(-force_dir1);
            out_friction.twist_r =
                utils::simd_inv(ii_twist_dir1.gdot(force_dir1) + ii_twist_dir2.gdot(-force_dir1));
            out_friction.twist_dists = twist_dists;
        }

        // Tangent part.
        let mut torque_dirs1 = [Default::default(); 2];
        let mut torque_dirs2 = [Default::default(); 2];
        let mut ii_torque_dirs1 = [Default::default(); 2];
        let mut ii_torque_dirs2 = [Default::default(); 2];

        for j in 0..2 {
            let torque_dir1 = dp1.gcross(tangents1[j]);
            let torque_dir2 = dp2.gcross(-tangents1[j]);
            let ii_torque_dir1 = poses1.ii.transform_vector(torque_dir1);
            let ii_torque_dir2 = poses2.ii.transform_vector(torque_dir2);

            let imsum = poses1.im + poses2.im;

            let r = tangents1[j].gdot(imsum.component_mul(&tangents1[j]))
                + ii_torque_dir1.gdot(torque_dir1)
                + ii_torque_dir2.gdot(torque_dir2);

            // TODO: add something similar to tangent velocity to the twist
            //       constraint for the case where the different points don’t
            //       have the same tangent vel?
            let rhs_wo_bias = tangent_vel.gdot(tangents1[j]);

            torque_dirs1[j] = torque_dir1;
            torque_dirs2[j] = torque_dir2;
            ii_torque_dirs1[j] = ii_torque_dir1;
            ii_torque_dirs2[j] = ii_torque_dir2;
            cold.tangent_rhs_wo_bias[j] = rhs_wo_bias;
            state.tangent.rhs[j] = rhs_wo_bias;
            out_friction.tangent_part.r[j] = r;
        }

        out_friction.tangent_part.torque_dir1 = torque_dirs1;
        out_friction.tangent_part.torque_dir2 = torque_dirs2;

        out_friction.tangent_part.r[2] = SimdReal::splat(2.0)
            * (ii_torque_dirs1[0].gdot(torque_dirs1[1]) + ii_torque_dirs2[0].gdot(torque_dirs2[1]));

        #[cfg(feature = "block-solver")]
        {
            // Coupling between consecutive normal-point pairs (see the coulomb builder): the
            // narrow-phase orders 4-point manifolds as two diagonal pairs, so each 2×2 block
            // spans the face in both directions and captures any rocking couple exactly.
            for k in 0..num_points / 2 {
                let k0 = k * 2;
                let k1 = k * 2 + 1;
                let pair_active = counts_simd.simd_gt(SimdReal::splat(k1 as Real));

                let imsum = poses1.im + poses2.im;
                let r0 = hot.normal_part[k0].r;
                let r1 = hot.normal_part[k1].r;

                let torque_dir1_0 = hot.normal_part[k0].torque_dir1;
                let torque_dir2_0 = hot.normal_part[k0].torque_dir2;
                let torque_dir1_1 = hot.normal_part[k1].torque_dir1;
                let torque_dir2_1 = hot.normal_part[k1].torque_dir2;

                let k12 = force_dir1.gdot(imsum.component_mul(&force_dir1))
                    + poses1
                        .ii
                        .transform_vector(torque_dir1_0)
                        .gdot(torque_dir1_1)
                    + poses2
                        .ii
                        .transform_vector(torque_dir2_0)
                        .gdot(torque_dir2_1);
                let (k11, k22) = (utils::simd_inv(r0), utils::simd_inv(r1));
                // See the coulomb builder: near-singular pairs fall back to the sequential path.
                let is_invertible = (k11 * k22 - k12 * k12)
                    .simd_gt(SimdReal::splat(BLOCK_SOLVER_MIN_CONDITION) * k11 * k22);

                // Degenerate or partially-active lanes store `[0, 0]`:
                // `solve_pair` degrades to the scalar soft solve of point k0.
                let block = is_invertible & pair_active;
                // `k12` stays on every lane: the degraded path propagates the first point's
                // impulse change to the second.
                hot.normal_part[k0].r_mat_elts =
                    [k12, SimdReal::splat(1.0).select(block, SimdReal::zero())];
                hot.normal_part[k1].r_mat_elts = [SimdReal::zero(); 2];
            }
        }
        min_dist.simd_horizontal_min()
    }

    /// One position iteration (see [`super::position_correction`]) over this chunk's points.
    pub fn correct_positions(
        &self,
        correction: &PositionCorrection<'_>,
        bodies: &mut SolverBodies,
    ) {
        let hot = &*self.hot;
        let num = hot.num_contacts as usize;
        let points = self.builder.infos[..num]
            .iter()
            .zip(&hot.normal_part[..num])
            .map(|(info, part)| PositionPoint {
                local_p1: info.local_p1,
                local_p2: info.local_p2,
                dist: info.dist,
                r: part.r,
                torque_dir1: part.torque_dir1,
                torque_dir2: part.torque_dir2,
                ii_torque_dir1: hot.ii1.transform_vector(part.torque_dir1),
                ii_torque_dir2: hot.ii2.transform_vector(part.torque_dir2),
            });
        correction.solve(
            hot.dir1,
            [hot.im1, hot.im2],
            [hot.solver_vel1, hot.solver_vel2],
            points,
            bodies,
        );
    }

    /// The substep update: each row's rhs from the current poses, and the impulses of the
    /// previous substep banked and scaled into this one's warm start.
    pub fn update(
        &mut self,
        params: &IntegrationParameters,
        solved_dt: Real,
        bodies: &SolverBodies,
        _multibodies: &MultibodyJointSet,
        // Per lane, the deepest penetration the bias corrects (see
        // `position_correction::bias_depth`; `-Real::MAX`: unlimited).
        bias_depth: SimdReal,
    ) {
        let _ = solved_dt;
        // Only the transform part of the poses is needed here: this gather does
        // half the transposition work of a full pose gather.
        let poses1 = bodies.gather_transforms(self.hot.solver_vel1);
        let poses2 = bodies.gather_transforms(self.hot.solver_vel2);
        let dists = self.separations(&poses1, &poses2);
        self.update_from(params, &poses1, &poses2, &dists, bias_depth);
    }

    /// Each active point's current separation, from the solver poses.
    #[inline]
    fn separations(
        &self,
        poses1: &SolverTransform<SimdReal>,
        poses2: &SolverTransform<SimdReal>,
    ) -> [SimdReal; MAX_MANIFOLD_POINTS] {
        let mut dists = [SimdReal::zero(); MAX_MANIFOLD_POINTS];
        let num = self.hot.num_contacts as usize;
        for (info, dist) in self.builder.infos[..num].iter().zip(&mut dists) {
            let p1 = poses1.transform_point(info.local_p1);
            let p2 = poses2.transform_point(info.local_p2);
            *dist = info.dist + (p1 - p2).gdot(self.hot.dir1);
        }
        dists
    }

    /// [`Self::update`] from the poses and separations it gathered.
    fn update_from(
        &mut self,
        params: &IntegrationParameters,
        poses1: &SolverTransform<SimdReal>,
        poses2: &SolverTransform<SimdReal>,
        dists: &[SimdReal; MAX_MANIFOLD_POINTS],
        bias_depth: SimdReal,
    ) {
        let TwistChunk {
            hot,
            friction,
            state,
            builder,
            cold,
        } = self;
        // Contacts touching a fixed body (world-attached side ⇒ solver-vel id `u32::MAX`)
        // use a stiffer "static" softness. Blend per lane with a 0/1 mask.
        let lane_static = |ii: usize| -> Real {
            (hot.solver_vel1[ii] == u32::MAX || hot.solver_vel2[ii] == u32::MAX) as u32 as Real
        };
        let is_static = SimdReal::from(array![lane_static]);
        let dyn_cfm = params.contact_softness.cfm_factor(params.dt);
        let static_cfm = params.static_contact_softness.cfm_factor(params.dt);
        let dyn_erp = params.contact_softness.erp_inv_dt(params.dt);
        let static_erp = params.static_contact_softness.erp_inv_dt(params.dt);
        let cfm_factor =
            SimdReal::splat(dyn_cfm) + is_static * SimdReal::splat(static_cfm - dyn_cfm);
        let inv_dt = SimdReal::splat(params.inv_dt());
        let erp_inv_dt =
            SimdReal::splat(dyn_erp) + is_static * SimdReal::splat(static_erp - dyn_erp);
        let max_corrective_velocity = SimdReal::splat(params.max_corrective_velocity());
        let warmstart_coeff = SimdReal::splat(params.warmstart_coefficient);

        let num = hot.num_contacts as usize;
        let tangents1 = [friction.tangent1, hot.dir1.gcross(friction.tangent1)];

        for ((&dist, point), accumulator) in dists
            .iter()
            .zip(&mut state.normal[..num])
            .zip(&mut cold.normal_accumulator)
        {
            // NOTE: the restitution seed is deliberately NOT part of the substep
            // rhs (the speculative slack would truncate the bounce there):
            // `Self::apply_restitution` applies it once, after all substeps.
            let rhs_wo_bias = dist.simd_max(SimdReal::zero()) * inv_dt;
            // No slop deadzone on the bias:
            // `allowed_linear_error` is geometric slop, not a solver deadzone.
            // A deadzone makes large piles settle deep, wedge, and creep.
            let rhs_bias = (dist.simd_max(bias_depth) * erp_inv_dt)
                .simd_clamp(-max_corrective_velocity, SimdReal::zero());
            // Separated (speculative) points are solved rigidly: the touchdown is perfectly
            // inelastic, which is what damps stack rocking. Only penetrating points get the
            // soft treatment (`NormalPointState::cfm_factor`, from the rhs's sign).
            point.rhs = rhs_wo_bias + rhs_bias;
            // Bank the previous substep's impulse before the warm-start scaling (see the
            // coulomb-friction `update`).
            *accumulator += point.impulse;
            point.impulse *= warmstart_coeff;
        }

        // tangent parts.
        {
            let p1 = poses1.transform_point(builder.local_friction_center1);
            let p2 = poses2.transform_point(builder.local_friction_center2);

            for j in 0..DIM - 1 {
                let bias = (p1 - p2).gdot(tangents1[j]) * inv_dt;
                state.tangent.rhs[j] = cold.tangent_rhs_wo_bias[j] + bias;
            }
            cold.tangent_accumulator += state.tangent.impulse;
            state.tangent.impulse *= warmstart_coeff;
            cold.twist_accumulator += state.twist_impulse;
            state.twist_impulse *= warmstart_coeff;
        }

        state.cfm_factor = cfm_factor;
    }

    /// Relax-pass update: recompute the unbiased rhs (speculative term included)
    /// from the CURRENT solver poses, stripping softness and penetration bias. Positions
    /// integrate between the biased and unbiased passes, so the separations `update` baked are
    /// stale by one substep; enforcing them makes a lifted edge read as still touching (its
    /// returning velocity cancelled), driving the rocking mode of tall stacks instead of damping it.
    pub fn update_rhs_wo_bias(
        &mut self,
        params: &IntegrationParameters,
        solved_dt: Real,
        bodies: &SolverBodies,
    ) {
        let _ = solved_dt;
        let poses1 = bodies.gather_transforms(self.hot.solver_vel1);
        let poses2 = bodies.gather_transforms(self.hot.solver_vel2);
        let dists = self.separations(&poses1, &poses2);
        self.set_rhs_wo_bias(params, &dists);
    }

    fn set_rhs_wo_bias(
        &mut self,
        params: &IntegrationParameters,
        dists: &[SimdReal; MAX_MANIFOLD_POINTS],
    ) {
        let inv_dt = SimdReal::splat(params.inv_dt());
        let num = self.hot.num_contacts as usize;
        for (&dist, point) in dists.iter().zip(&mut self.state.normal[..num]) {
            // See `update`: the restitution seed is applied by `apply_restitution`, not here.
            // With the constraint's `cfm_factor` at one, every point is solved rigidly.
            point.rhs = dist.simd_max(SimdReal::zero()) * inv_dt;
        }
        self.state.cfm_factor = SimdReal::splat(1.0);
        self.state.tangent.rhs = self.cold.tangent_rhs_wo_bias;
    }

    /// Ember: the last relax-pass solve of a substep followed by the next substep's
    /// [`Self::update`], from one gather of the poses. Nothing moves the bodies between the
    /// relax pass and the next substep's update, so both read the same separations, and the
    /// update reads only this chunk's own impulses, which no other chunk writes: the results
    /// are the bits of the separate passes, with one sweep over the builders and one gather of
    /// the poses a substep instead of two.
    pub fn relax_then_update(
        &mut self,
        params: &IntegrationParameters,
        bodies: &mut SolverBodies,
        solve_friction: bool,
        bias_depth: SimdReal,
    ) {
        let poses1 = bodies.gather_transforms(self.hot.solver_vel1);
        let poses2 = bodies.gather_transforms(self.hot.solver_vel2);
        let dists = self.separations(&poses1, &poses2);
        self.set_rhs_wo_bias(params, &dists);
        self.solve(bodies, true, solve_friction);
        self.update_from(params, &poses1, &poses2, &dists, bias_depth);
    }

    /// Does any active point of this chunk hold a restitution seed (an approaching bouncy
    /// contact captured at prepare time)? Cheap pre-check gating [`Self::apply_restitution`].
    pub fn has_bouncy_seed(&self) -> bool {
        let num = (self.hot.num_contacts as usize).min(MAX_MANIFOLD_POINTS);
        self.cold.restitution_seed[..num]
            .iter()
            .any(|seed| seed.simd_lt(SimdReal::zero()).any())
    }

    /// End-of-step restitution pass (box2d-style): after all substeps, drive each bouncy
    /// point's normal velocity to its prepare-time `restitution * approach_velocity`, gated
    /// on the point having applied an impulse. See `ContactConstraintNormalPart::solve_restitution`.
    pub fn apply_restitution(&mut self, bodies: &mut SolverBodies) {
        if !self.has_bouncy_seed() {
            return;
        }
        let TwistChunk {
            hot, state, cold, ..
        } = self;

        let mut solver_vel1 = bodies.gather_vels(hot.solver_vel1);
        let mut solver_vel2 = bodies.gather_vels(hot.solver_vel2);

        let num = hot.num_contacts as usize;
        for k in 0..num {
            hot.normal_part[k].solve_restitution(
                &mut state.normal[k],
                cold.normal_accumulator[k],
                cold.restitution_seed[k],
                &hot.dir1,
                &hot.im1,
                &hot.im2,
                &hot.ii1,
                &hot.ii2,
                &mut solver_vel1,
                &mut solver_vel2,
            );
        }

        bodies.scatter_vels(hot.solver_vel1, solver_vel1);
        bodies.scatter_vels(hot.solver_vel2, solver_vel2);
    }

    /// Applies the chunk's warm-start impulses.
    pub fn warmstart(&mut self, bodies: &mut SolverBodies) {
        let TwistChunk {
            hot,
            friction,
            state,
            ..
        } = self;
        let mut solver_vel1 = bodies.gather_vels(hot.solver_vel1);
        let mut solver_vel2 = bodies.gather_vels(hot.solver_vel2);

        let num = hot.num_contacts as usize;

        /*
         * Warmstart restitution.
         */
        for (part, point) in hot.normal_part[..num].iter().zip(&state.normal) {
            part.warmstart(
                point.impulse,
                &hot.dir1,
                &hot.im1,
                &hot.im2,
                &hot.ii1,
                &hot.ii2,
                &mut solver_vel1,
                &mut solver_vel2,
            );
        }

        /*
         * Warmstart friction.
         */
        let tangents1 = [&friction.tangent1, &hot.dir1.gcross(friction.tangent1)];

        friction.tangent_part.warmstart(
            &state.tangent.impulse,
            tangents1,
            &hot.im1,
            &hot.im2,
            &hot.ii1,
            &hot.ii2,
            &mut solver_vel1,
            &mut solver_vel2,
        );
        // NOTE: if there is only 1 contact, the twist part has no effect (its
        //       effective mass isn't even initialized by the builder).
        if hot.num_contacts > 1 {
            twist_part::warmstart(
                state.twist_impulse,
                &hot.dir1,
                &hot.ii1,
                &hot.ii2,
                &mut solver_vel1,
                &mut solver_vel2,
            );
        }

        bodies.scatter_vels(hot.solver_vel1, solver_vel1);
        bodies.scatter_vels(hot.solver_vel2, solver_vel2);
    }

    /// One solve of the chunk's rows: the normal rows if `solve_restitution`, then the
    /// friction rows if `solve_friction` (only then is [`TwistFrictionPart`] read).
    pub fn solve(
        &mut self,
        bodies: &mut SolverBodies,
        solve_restitution: bool,
        solve_friction: bool,
    ) {
        let TwistChunk {
            hot,
            friction,
            state,
            ..
        } = self;
        let mut solver_vel1 = bodies.gather_vels(hot.solver_vel1);
        let mut solver_vel2 = bodies.gather_vels(hot.solver_vel2);

        let num = hot.num_contacts as usize;
        let cfm_factor = state.cfm_factor;
        let parts = &hot.normal_part[..num];
        let points = &mut state.normal[..num];

        /*
         * Solve restitution.
         */
        if solve_restitution {
            #[cfg(feature = "block-solver")]
            {
                for (pair, pair_points) in parts.chunks_exact(2).zip(points.chunks_exact_mut(2)) {
                    let [point_a, point_b] = pair_points else {
                        unreachable!()
                    };
                    ContactConstraintNormalPartSlim::solve_pair(
                        &pair[0],
                        &pair[1],
                        point_a,
                        point_b,
                        &hot.dir1,
                        &hot.im1,
                        &hot.im2,
                        &hot.ii1,
                        &hot.ii2,
                        cfm_factor,
                        &mut solver_vel1,
                        &mut solver_vel2,
                    );
                }
                if num % 2 == 1 {
                    parts[num - 1].solve(
                        &mut points[num - 1],
                        &hot.dir1,
                        &hot.im1,
                        &hot.im2,
                        &hot.ii1,
                        &hot.ii2,
                        cfm_factor,
                        &mut solver_vel1,
                        &mut solver_vel2,
                    );
                }
            }
            #[cfg(not(feature = "block-solver"))]
            for (part, point) in parts.iter().zip(points.iter_mut()) {
                part.solve(
                    point,
                    &hot.dir1,
                    &hot.im1,
                    &hot.im2,
                    &hot.ii1,
                    &hot.ii2,
                    cfm_factor,
                    &mut solver_vel1,
                    &mut solver_vel2,
                );
            }
        }

        /*
         * Solve friction.
         */
        if solve_friction {
            let tangents1 = [&friction.tangent1, &hot.dir1.gcross(friction.tangent1)];

            let mut tangent_limit = SimdReal::zero();
            let mut twist_limit = SimdReal::zero();
            for (point, dist) in points.iter().zip(friction.twist_dists.iter()) {
                tangent_limit += point.impulse;
                // The twist limit is computed as the sum of impulses multiplied by the
                // lever-arm length relative to the friction center. The rational is that
                // the further the point is from the friction center, the stronger angular
                // resistance it can offer.
                twist_limit += point.impulse * *dist;
            }

            // Multiply by the friction coefficient.
            tangent_limit *= friction.limit;
            twist_limit *= friction.limit;

            // Twist first, then central friction: the twist solve changes the
            // angular velocities the central-friction constraint reads at its lever arms.
            // NOTE: if there is only 1 contact, the twist part has no effect.
            if hot.num_contacts > 1 {
                twist_part::solve(
                    friction.twist_r,
                    &mut state.twist_impulse,
                    &hot.dir1,
                    &hot.ii1,
                    &hot.ii2,
                    twist_limit,
                    &mut solver_vel1,
                    &mut solver_vel2,
                );
            }

            friction.tangent_part.solve(
                &mut state.tangent,
                tangents1,
                &hot.im1,
                &hot.im2,
                &hot.ii1,
                &hot.ii2,
                tangent_limit,
                &mut solver_vel1,
                &mut solver_vel2,
            );
        }

        bodies.scatter_vels(hot.solver_vel1, solver_vel1);
        bodies.scatter_vels(hot.solver_vel2, solver_vel2);
    }

    /// Writes the step's impulses back to the manifolds' points, for the next step's warm
    /// start and the contact events.
    pub fn writeback_impulses(&self, manifolds_all: &ManifoldStore) {
        let TwistChunk {
            hot,
            friction,
            state,
            cold,
            ..
        } = self;
        // The stored impulses are serialized state: canonicalize signed zeros (see
        // `utils::canonicalize_zero`) so snapshots stay cross-platform deterministic.
        let warmstart_tangent_impulses = utils::canonicalize_zero(state.tangent.impulse);
        // World-space friction impulse (see `ContactData::warmstart_tangent_world`).
        let tangent2 = hot.dir1.gcross(friction.tangent1);
        let warmstart_tangent_world = utils::canonicalize_zero(
            friction.tangent1 * warmstart_tangent_impulses.x
                + tangent2 * warmstart_tangent_impulses.y,
        );
        let (wx, wy, wz): ([Real; SIMD_WIDTH], [Real; SIMD_WIDTH], [Real; SIMD_WIDTH]) = (
            warmstart_tangent_world.x.into(),
            warmstart_tangent_world.y.into(),
            warmstart_tangent_world.z.into(),
        );
        let warmstart_twist_impulses: [_; SIMD_WIDTH] =
            utils::canonicalize_zero(state.twist_impulse).into();

        for k in 0..hot.num_contacts as usize {
            let warmstart_impulses: [_; SIMD_WIDTH] =
                utils::canonicalize_zero(state.normal[k].impulse).into();
            let impulses: [_; SIMD_WIDTH] =
                utils::canonicalize_zero(cold.normal_accumulator[k] + state.normal[k].impulse)
                    .into();

            for ii in 0..SIMD_WIDTH {
                let contact_id = cold.manifold_contact_id[k][ii];
                // `u8::MAX` = inactive slot (this lane's manifold has fewer
                // than `k + 1` active contacts).
                if !cold.manifold_id[ii].is_padding() && contact_id != u8::MAX {
                    // SAFETY: each (edge, ordinal) lane belongs to exactly one
                    //         constraint chunk; no other live reference exists.
                    let manifold = unsafe { manifolds_all.get_mut(cold.manifold_id[ii]) };
                    let active_contact = &mut manifold.points[contact_id as usize];
                    active_contact.data.warmstart_impulse = warmstart_impulses[ii];
                    active_contact.data.impulse = impulses[ii];
                    active_contact.data.warmstart_tangent_impulse =
                        warmstart_tangent_impulses.extract(ii);
                    active_contact.data.warmstart_tangent_world =
                        crate::math::Vector::new(wx[ii], wy[ii], wz[ii]);
                    active_contact.data.warmstart_twist_impulse = warmstart_twist_impulses[ii];
                }
            }
        }
    }
}

#[cfg(test)]
mod test {
    use super::*;
    use crate::geometry::SolverContact;
    use crate::math::Vector;
    use parry::shape::PackedFeatureId;

    fn vect(x: Real, y: Real) -> Vector {
        Vector::new(x, y, 0.3 * x - 0.1 * y)
    }

    /// See the coulomb kernel's twin: a world-attached manifold with `n`
    /// distinct contacts and non-trivial warm-start data.
    fn test_manifold(n: usize, seed: Real) -> ContactManifold {
        let mut m = ContactManifold::new();
        m.data.normal = Vector::new(0.0, 1.0, 0.0);
        m.data.friction = 0.7;
        m.data.restitution = 0.0;
        m.data.relative_dominance = 0;
        m.data.solver_body_ids = [u32::MAX; 2];
        for k in 0..n {
            let kf = k as Real;
            let mut pt = parry::query::TrackedContact::<crate::geometry::ContactData>::new(
                vect(seed + kf, 0.5),
                vect(seed + kf, -0.5),
                PackedFeatureId::face(k as u32),
                PackedFeatureId::face(k as u32),
                -0.01,
            );
            pt.data.warmstart_impulse = seed + kf + 0.25;
            pt.data.warmstart_tangent_impulse[0] = seed - kf * 0.5;
            pt.data.warmstart_tangent_impulse[1] = seed * 0.5 + kf;
            pt.data.warmstart_twist_impulse = seed * 0.25 + kf;
            pt.data.impulse = 1.0;
            m.points.push(pt);
            m.data.solver_contacts.push(SolverContact {
                anchor1: vect(0.3 * kf + seed, 0.5),
                anchor2: vect(0.3 * kf + seed, -0.5),
                dist: -0.01,
                tangent_velocity: vect(0.0, 0.0) * 0.0,
                contact_id: [k as crate::geometry::ContactId],
                padding: [0.0],
            });
        }
        m
    }

    fn chunk_ids() -> [ContactRef; SIMD_WIDTH] {
        core::array::from_fn(|ii| ContactRef {
            edge: ii as u32,
            manifold: 0,
        })
    }

    /// One chunk generated from `manifolds` (world-attached: no solver bodies).
    fn generate_chunk(manifolds: [&ContactManifold; SIMD_WIDTH]) -> TwistConstraints {
        let mut set = TwistConstraints::default();
        // SAFETY: every part is plain SIMD floats and integers.
        unsafe { set.reset(1) };
        set.chunk(0).generate(
            chunk_ids(),
            manifolds,
            &RigidBodySet::new(),
            &SolverBodies::default(),
        );
        set
    }

    /// Mixed-count masking property for the twist kernel: active slots match the uniform
    /// reference lanes bit-exactly (including the count-weighted friction-center aggregates),
    /// inactive slots hold the neutral fill, single-point lanes have no twist warm-start.
    #[test]
    fn mixed_count_generate_matches_uniform_lanes_and_neutral_fill() {
        if SIMD_WIDTH < 2 {
            return;
        }
        let m_full = test_manifold(MAX_MANIFOLD_POINTS, 1.0);
        let m_one = test_manifold(1, 2.0);
        let mixed: [&ContactManifold; SIMD_WIDTH] =
            core::array::from_fn(|ii| if ii % 2 == 0 { &m_full } else { &m_one });
        let mut mixed = generate_chunk(mixed);
        let mut full = generate_chunk([&m_full; SIMD_WIDTH]);
        let mut one = generate_chunk([&m_one; SIMD_WIDTH]);
        let (cm, cf, co) = (mixed.chunk(0), full.chunk(0), one.chunk(0));

        assert_eq!(cm.hot.num_contacts as usize, MAX_MANIFOLD_POINTS);

        for ii in 0..SIMD_WIDTH {
            let (uni, count) = if ii % 2 == 0 {
                (&cf, MAX_MANIFOLD_POINTS)
            } else {
                (&co, 1)
            };
            for k in 0..MAX_MANIFOLD_POINTS {
                let (np, impulse) = (&cm.hot.normal_part[k], cm.state.normal[k].impulse);
                if k < count {
                    let unp = &uni.hot.normal_part[k];
                    assert_eq!(np.r.extract(ii), unp.r.extract(ii));
                    assert_eq!(impulse.extract(ii), uni.state.normal[k].impulse.extract(ii));
                    assert_eq!(
                        cm.cold.manifold_contact_id[k][ii],
                        uni.cold.manifold_contact_id[k][ii]
                    );
                } else {
                    assert_eq!(cm.cold.manifold_contact_id[k][ii], u8::MAX);
                    assert_eq!(np.r.extract(ii), 0.0);
                    assert_eq!(impulse.extract(ii), 0.0);
                    assert_eq!(cm.friction.twist_dists[k].extract(ii), 0.0);
                }
            }

            // The count-weighted aggregates (friction center → tangent lever
            // arms, averaged warm-starts) must not see the duplicated gathers.
            for j in 0..2 {
                assert_eq!(
                    cm.state.tangent.impulse[j].extract(ii),
                    uni.state.tangent.impulse[j].extract(ii)
                );
            }
            // The friction center's lever arm, through the tangent jacobians.
            for j in 0..2 {
                let (m, u) = (
                    cm.friction.tangent_part.torque_dir1[j],
                    uni.friction.tangent_part.torque_dir1[j],
                );
                assert_eq!(m.x.extract(ii), u.x.extract(ii));
                assert_eq!(m.y.extract(ii), u.y.extract(ii));
                assert_eq!(m.z.extract(ii), u.z.extract(ii));
            }

            if count < 2 {
                // Single-point lanes: no twist lever arm, no twist warm-start.
                assert_eq!(cm.state.twist_impulse.extract(ii), 0.0);
            } else {
                assert_eq!(
                    cm.state.twist_impulse.extract(ii),
                    uni.state.twist_impulse.extract(ii)
                );
                for k in 0..count {
                    assert_eq!(
                        cm.friction.twist_dists[k].extract(ii),
                        uni.friction.twist_dists[k].extract(ii)
                    );
                }
            }
        }
    }

    /// Ember: four lanes of manifolds between pairs of distinct moving bodies, with `n`
    /// penetrating or separated points each, and the bodies they act on.
    fn moving_chunk(n: usize) -> (SolverBodies, [ContactManifold; SIMD_WIDTH]) {
        use crate::dynamics::solver::solver_body::{SolverPose, SolverVel};
        let mut bodies = SolverBodies::default();
        for i in 0..2 * SIMD_WIDTH {
            let f = i as Real + 1.0;
            bodies.flags.push(0);
            let mut vel = SolverVel::<Real>::default();
            // The pairs of lanes 0 and 1 move into each other, those of lanes 2 and 3 apart.
            let approach = if (i % 2 == 0) == (i / 2 < 2) {
                -1.0
            } else {
                1.0
            };
            vel.linear = Vector::new(0.1 * f, approach, 0.05 * f);
            vel.angular = Vector::new(-0.02 * f, 0.1, 0.03);
            bodies.vels.push(vel);
            bodies.poses.push(SolverPose {
                rotation: crate::math::Rotation::from_scaled_axis(Vector::new(0.1 * f, -0.2, 0.3)),
                translation: Vector::new(0.01 * f, 1.0 + 0.02 * f, -0.01 * f),
                ii: parry::utils::SdpMatrix3::new(f, 0.1, 0.2, 2.0 * f, 0.3, 3.0 * f),
                im: Vector::splat(1.0 / f),
            });
        }
        let manifolds = core::array::from_fn(|lane| {
            let mut m = test_manifold(n, lane as Real);
            m.data.solver_body_ids = [2 * lane as u32, 2 * lane as u32 + 1];
            for (k, contact) in m.data.solver_contacts.iter_mut().enumerate() {
                // Alternately penetrating and separated points.
                contact.anchor2.y += if k % 2 == 0 { 0.01 } else { -0.03 };
            }
            m
        });
        (bodies, manifolds)
    }

    fn vel_bits(bodies: &SolverBodies) -> std::vec::Vec<u32> {
        bodies
            .vels
            .iter()
            .flat_map(|v| {
                [
                    v.linear.x,
                    v.linear.y,
                    v.linear.z,
                    v.angular.x,
                    v.angular.y,
                    v.angular.z,
                ]
            })
            .map(Real::to_bits)
            .collect()
    }

    /// Every field of a chunk, to compare two chunks bit for bit.
    fn chunk_debug(set: &mut TwistConstraints) -> std::string::String {
        std::format!("{:?}", set.chunk(0))
    }

    fn copy_chunk(from: &mut TwistConstraints) -> TwistConstraints {
        let mut to = TwistConstraints::default();
        // SAFETY: every part is plain SIMD floats and integers.
        unsafe { to.reset(1) };
        let (src, dst) = (from.chunk(0), to.chunk(0));
        *dst.hot = *src.hot;
        *dst.friction = *src.friction;
        *dst.state = *src.state;
        *dst.builder = *src.builder;
        *dst.cold = *src.cold;
        to
    }

    /// Ember: `relax_then_update` gives exactly the bits of the relax-pass solve followed by a
    /// separate `update` (the solver's order without the fusion).
    #[test]
    fn relax_then_update_matches_the_separate_passes() {
        let params = IntegrationParameters::default();
        let multibodies = MultibodyJointSet::new();
        for n in [1, 3, MAX_MANIFOLD_POINTS] {
            let (mut bodies, manifolds) = moving_chunk(n);
            let refs: [&ContactManifold; SIMD_WIDTH] = core::array::from_fn(|ii| &manifolds[ii]);
            let mut set = TwistConstraints::default();
            // SAFETY: every part is plain SIMD floats and integers.
            unsafe { set.reset(1) };
            set.chunk(0)
                .generate(chunk_ids(), refs, &RigidBodySet::new(), &bodies);
            // A substep's biased half, so the impulses are not the warm-start ones.
            let depth = SimdReal::splat(-0.02);
            {
                let mut chunk = set.chunk(0);
                chunk.update(&params, 0.0, &bodies, &multibodies, depth);
                chunk.warmstart(&mut bodies);
                chunk.solve(&mut bodies, true, true);
            }
            for pose in &mut bodies.poses {
                pose.translation.y -= 0.004;
            }

            let (mut bodies_a, mut a) = (SolverBodies::default(), copy_chunk(&mut set));
            bodies_a.vels = bodies.vels.clone();
            bodies_a.poses = bodies.poses.clone();
            bodies_a.flags = bodies.flags.clone();
            {
                let mut chunk = a.chunk(0);
                chunk.update_rhs_wo_bias(&params, params.dt, &bodies_a);
                chunk.solve(&mut bodies_a, true, true);
                chunk.update(&params, params.dt, &bodies_a, &multibodies, depth);
            }

            let mut b = copy_chunk(&mut set);
            let before = vel_bits(&bodies);
            b.chunk(0)
                .relax_then_update(&params, &mut bodies, true, depth);
            // Not vacuous: the relax solve pushed the bodies, the points bear loads.
            assert_ne!(before, vel_bits(&bodies));
            let chunk = b.chunk(0);
            let loaded = chunk.cold.normal_accumulator[..n]
                .iter()
                .any(|accumulator| accumulator.simd_gt(SimdReal::splat(1.0e-3)).any());
            assert!(loaded, "{n} points");

            assert_eq!(chunk_debug(&mut a), chunk_debug(&mut b), "{n} points");
            assert_eq!(vel_bits(&bodies_a), vel_bits(&bodies), "{n} points");
        }
    }

    /// Ember: the solver streams these from memory many times a step (see the module docs):
    /// keep them from growing back, and the parts every solve pass reads apart from the rest.
    #[test]
    fn twist_constraints_stay_compact() {
        if SIMD_WIDTH != 4 {
            return;
        }
        use core::mem::size_of;
        let sizes = (
            size_of::<ContactWithTwistFriction>(),
            size_of::<TwistFrictionPart>(),
            size_of::<TwistSolveState>(),
            size_of::<ContactWithTwistFrictionBuilder>(),
            size_of::<TwistColdPart>(),
        );
        #[cfg(not(feature = "block-solver"))]
        assert_eq!(sizes, (832, 384, 224, 544, 256));
        #[cfg(feature = "block-solver")]
        assert_eq!(sizes, (960, 384, 224, 544, 256));
    }
}
