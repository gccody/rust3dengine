// Modified for Ember: see third_party/README.md.
use crate::math::{Pose, Real, Vector};
use crate::query::contact_manifolds::{NormalConstraints, NormalConstraintsPair};
use crate::query::{
    self,
    gjk::{GJKResult, VoronoiSimplex},
    ContactManifold, TrackedContact,
};
use crate::shape::{PackedFeatureId, PolygonalFeature, PolygonalFeatureMap, Shape};

/// Computes the contact manifold between two convex shapes implementing the `PolygonalSupportMap`
/// trait, both represented as `Shape` trait-objects.
pub fn contact_manifold_pfm_pfm_shapes<ManifoldData, ContactData>(
    pos12: &Pose,
    shape1: &dyn Shape,
    shape2: &dyn Shape,
    normal_constraints1: Option<&dyn NormalConstraints>,
    normal_constraints2: Option<&dyn NormalConstraints>,
    prediction: Real,
    manifold: &mut ContactManifold<ManifoldData, ContactData>,
) where
    ManifoldData: Default,
    ContactData: Default + Copy,
{
    // Modified for Ember: two cylinders with parallel axes (an upright stack,
    // a pile spawned without rotations) have an exact contact; GJK and EPA
    // spent ~40 µs a deeply overlapping pair converging on its round side.
    #[cfg(feature = "dim3")]
    if let (Some(c1), Some(c2)) = (shape1.as_cylinder(), shape2.as_cylinder()) {
        if let Some(parallel) = ParallelCylinders::new(pos12, c1, c2) {
            pfm_pfm_with(
                pos12,
                c1,
                0.0,
                normal_constraints1,
                c2,
                0.0,
                normal_constraints2,
                manifold,
                |_| parallel.contact(prediction),
            );
            return;
        }
    }
    if let (Some((pfm1, border_radius1)), Some((pfm2, border_radius2))) = (
        shape1.as_polygonal_feature_map(),
        shape2.as_polygonal_feature_map(),
    ) {
        contact_manifold_pfm_pfm(
            pos12,
            pfm1,
            border_radius1,
            normal_constraints1,
            pfm2,
            border_radius2,
            normal_constraints2,
            prediction,
            manifold,
        );
    }
}

/// Computes the contact manifold between two convex shapes implementing the `PolygonalSupportMap` trait.
pub fn contact_manifold_pfm_pfm<'a, ManifoldData, ContactData, S1, S2>(
    pos12: &Pose,
    pfm1: &'a S1,
    border_radius1: Real,
    normal_constraints1: Option<&dyn NormalConstraints>,
    pfm2: &'a S2,
    border_radius2: Real,
    normal_constraints2: Option<&dyn NormalConstraints>,
    prediction: Real,
    manifold: &mut ContactManifold<ManifoldData, ContactData>,
) where
    S1: ?Sized + PolygonalFeatureMap,
    S2: ?Sized + PolygonalFeatureMap,
    ManifoldData: Default,
    ContactData: Default + Copy,
{
    let total_prediction = prediction + border_radius1 + border_radius2;
    pfm_pfm_with(
        pos12,
        pfm1,
        border_radius1,
        normal_constraints1,
        pfm2,
        border_radius2,
        normal_constraints2,
        manifold,
        |init_dir| {
            query::details::contact_support_map_support_map_with_params(
                pos12,
                pfm1,
                pfm2,
                total_prediction,
                &mut VoronoiSimplex::new(),
                init_dir,
            )
        },
    );
}

/// The manifold of [`contact_manifold_pfm_pfm`] from the closest points
/// `contact` computes (Modified for Ember: shared with the exact contact of
/// parallel cylinders).
#[allow(clippy::too_many_arguments)]
fn pfm_pfm_with<'a, ManifoldData, ContactData, S1, S2>(
    pos12: &Pose,
    pfm1: &'a S1,
    border_radius1: Real,
    normal_constraints1: Option<&dyn NormalConstraints>,
    pfm2: &'a S2,
    border_radius2: Real,
    normal_constraints2: Option<&dyn NormalConstraints>,
    manifold: &mut ContactManifold<ManifoldData, ContactData>,
    contact: impl FnOnce(Option<Vector>) -> GJKResult,
) where
    S1: ?Sized + PolygonalFeatureMap,
    S2: ?Sized + PolygonalFeatureMap,
    ManifoldData: Default,
    ContactData: Default + Copy,
{
    // We use very small thresholds for the manifold update because something to high would
    // cause numerical drifts with the effect of introducing bumps in
    // what should have been smooth rolling motions.
    if manifold.try_update_contacts_eps(pos12, crate::utils::COS_1_DEGREES, 1.0e-6) {
        return;
    }

    let init_dir = (manifold.local_n1).try_normalize();
    let contact = contact(init_dir);

    // Modified for Ember: a copy on the stack (manifolds hold up to four
    // points) instead of a heap clone per pair and step.
    let old_manifold_points =
        smallvec::SmallVec::<[_; 4]>::from_slice(&manifold.points);
    manifold.clear();

    match contact {
        GJKResult::ClosestPoints(p1, p2_1, dir) => {
            let mut local_n1 = dir;
            let mut local_n2 = pos12.rotation.inverse() * -dir;
            let dist = (p2_1 - p1).dot(local_n1);

            if !(normal_constraints1, normal_constraints2).project_local_normals(
                pos12,
                &mut local_n1,
                &mut local_n2,
            ) {
                // The contact got completely discarded by the normal correction.
                return;
            }

            let mut feature1 = PolygonalFeature::default();
            let mut feature2 = PolygonalFeature::default();
            pfm1.local_support_feature_toward(local_n1, p1, &mut feature1);
            pfm2.local_support_feature_toward(
                local_n2,
                pos12.inverse_transform_point(p2_1),
                &mut feature2,
            );

            PolygonalFeature::contacts(
                pos12,
                &pos12.inverse(),
                local_n1,
                local_n2,
                &feature1,
                &feature2,
                manifold,
                false,
            );

            if (cfg!(feature = "dim3") || cfg!(feature = "dim2") && manifold.points.is_empty())
                // If normal constraints changed the GJK direction, it is no longer valid so we cant use it for this additional contact.
                && local_n1 == dir
            {
                let contact = TrackedContact::new(
                    p1,
                    pos12.inverse_transform_point(p2_1),
                    PackedFeatureId::UNKNOWN, // TODO: We don't know what features are involved.
                    PackedFeatureId::UNKNOWN,
                    (p2_1 - p1).dot(local_n1),
                );
                manifold.points.push(contact);
            }

            if normal_constraints1.is_some() || normal_constraints2.is_some() {
                // HACK: some normal correction can lead to very incorrect penetration
                //       depth, e.g., if the other object extends very far toward that direction.
                //       This is caused by the locality of the convex/convex check.
                //       I haven’t found a good mathematically robust approach to account for
                //       that locally, so for now, we eliminate points that are large divergence
                //       relative to the unconstrained penetration distance.
                manifold
                    .points
                    .retain(|pt| dist >= 0.0 || pt.dist >= 0.0 || pt.dist >= dist * 5.0);
            }

            // Adjust points to take the radius into account.
            if border_radius1 != 0.0 || border_radius2 != 0.0 {
                for contact in &mut manifold.points {
                    contact.local_p1 += local_n1 * border_radius1;
                    contact.local_p2 += local_n2 * border_radius2;
                    contact.dist -= border_radius1 + border_radius2;
                }
            }

            manifold.local_n1 = local_n1;
            manifold.local_n2 = local_n2;
        }
        GJKResult::NoIntersection(dir) => {
            // Use the manifold normal as a cache.
            manifold.local_n1 = dir;
        }
        _ => {
            // Reset the cached direction.
            manifold.local_n1 = Vector::ZERO;
        }
    }

    // Transfer impulses.
    manifold.match_contacts(&old_manifold_points);
}

/// Two cylinders whose axes are parallel (Modified for Ember).
///
/// Their Minkowski difference is a cylinder too, of the summed radius and
/// half-height around the second cylinder's centre, so the closest points
/// (or the shallowest way out of an overlap) follow from where that centre
/// lies: beside it (the curved sides touch), above or below it (the caps
/// touch) or diagonally off a rim (separated only: the rims are closest).
#[cfg(feature = "dim3")]
#[derive(Copy, Clone, Debug)]
struct ParallelCylinders {
    /// The second cylinder's centre in the first one's space.
    centre: Vector,
    /// Radii and half-heights of the first and second cylinder.
    r1: Real,
    r2: Real,
    h1: Real,
    h2: Real,
}

#[cfg(feature = "dim3")]
impl ParallelCylinders {
    /// Largest displacement of the second cylinder's surface that treating
    /// its axis as parallel may ignore. EPA's own tolerance is about the same
    /// (`100 * f32::EPSILON`), so the exact contact is never coarser than
    /// the one it replaces.
    const TOLERANCE: Real = 1.0e-5;

    /// `None` unless the second cylinder's axis is parallel to the first
    /// one's (within [`Self::TOLERANCE`] at its rim).
    fn new(pos12: &Pose, c1: &crate::shape::Cylinder, c2: &crate::shape::Cylinder) -> Option<Self> {
        let axis = pos12.rotation * Vector::Y;
        let tilt = (axis.x * axis.x + axis.z * axis.z).sqrt();
        let reach = c2.half_height + c2.radius;
        if !(tilt * reach <= Self::TOLERANCE && pos12.translation.is_finite()) {
            return None;
        }
        Some(Self {
            centre: pos12.translation,
            r1: c1.radius,
            r2: c2.radius,
            h1: c1.half_height,
            h2: c2.half_height,
        })
    }

    /// The closest points (on the first cylinder, and on the second one in
    /// the first one's space) and the normal from the first toward the
    /// second, as `contact_support_map_support_map_with_params` reports
    /// them: `ClosestPoints` when the cylinders overlap or are at most
    /// `prediction` apart, `NoIntersection` otherwise.
    fn contact(&self, prediction: Real) -> GJKResult {
        let Self {
            centre: c,
            r1,
            r2,
            h1,
            h2,
        } = *self;
        let horizontal = Vector::new(c.x, 0.0, c.z);
        let d = horizontal.length();
        let u = if d > 0.0 { horizontal / d } else { Vector::X };
        let s: Real = if c.y >= 0.0 { 1.0 } else { -1.0 };
        let (radii, heights) = (r1 + r2, h1 + h2);
        // Midpoints of the overlap of the two cylinders' height ranges and
        // of their discs along `u` (where a side or cap contact sits).
        let mid_y = ((-h1).max(c.y - h2) + h1.min(c.y + h2)) * 0.5;
        let mid_r = ((-r1).max(d - r2) + r1.min(d + r2)) * 0.5;
        let side = || {
            let p1 = u * r1 + Vector::Y * mid_y;
            let p2 = horizontal - u * r2 + Vector::Y * mid_y;
            GJKResult::ClosestPoints(p1, p2, u)
        };
        let cap = || {
            let at = u * mid_r;
            let p1 = at + Vector::Y * (s * h1);
            let p2 = at + Vector::Y * (c.y - s * h2);
            GJKResult::ClosestPoints(p1, p2, Vector::Y * s)
        };
        let out_side = d - radii;
        let out_cap = c.y.abs() - heights;
        if out_side <= 0.0 && out_cap <= 0.0 {
            // Touching or overlapping: leave through whichever is shallower
            // (caps resting on each other have a zero-depth way out).
            return if out_side > out_cap { side() } else { cap() };
        }
        if out_cap <= 0.0 {
            // Beside each other.
            return if out_side <= prediction {
                side()
            } else {
                GJKResult::NoIntersection(u)
            };
        }
        if out_side <= 0.0 {
            // One above the other.
            return if out_cap <= prediction {
                cap()
            } else {
                GJKResult::NoIntersection(Vector::Y * s)
            };
        }
        // Diagonally apart: the rims are closest.
        let p1 = u * r1 + Vector::Y * (s * h1);
        let p2 = horizontal - u * r2 + Vector::Y * (c.y - s * h2);
        let gap = p2 - p1;
        let dist = gap.length();
        let n = if dist > 0.0 { gap / dist } else { u };
        if dist <= prediction {
            GJKResult::ClosestPoints(p1, p2, n)
        } else {
            GJKResult::NoIntersection(n)
        }
    }
}
