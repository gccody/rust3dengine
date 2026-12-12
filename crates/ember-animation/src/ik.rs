//! Inverse kinematics solvers: a two-bone chain reaching for a target (arms, legs), turning
//! a direction towards a point within a cone (heads and eyes looking at something) and
//! tilting a rotation onto a surface normal (feet on a slope).
//!
//! **Why world-space deltas.** The solvers take world positions and directions and return
//! world-space rotations to *pre-multiply* onto the bones' current world rotations. They
//! never see a hierarchy, so the runtime decides where poses come from (an animated
//! skeleton of entities) and how a world rotation becomes a local one (through each bone's
//! parent). That keeps this crate free of entities and the math testable on plain points.
//!
//! **Determinism and garbage.** Every function is pure. Degenerate input (zero-length
//! bones, a target on the root, non-finite values) yields the identity, never NaN, so a
//! broken rig stays in its animated pose instead of vanishing.

use glam::{Quat, Vec3};

/// Below this length a vector counts as zero.
const EPS: f32 = 1e-5;

/// The rotations that make a two-bone chain (root → mid → tip, e.g. shoulder → elbow →
/// wrist) reach a target. Apply them to the bones' world rotations as
/// `root_world' = root * root_world` and `mid_world' = root * mid * mid_world`: `mid` bends
/// the middle joint, `root` swings the whole chain (and so also carries the middle bone).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct TwoBoneSolution {
    /// World-space rotation applied to the root bone (after `mid`).
    pub root: Quat,
    /// World-space rotation applied to the middle bone, before `root`.
    pub mid: Quat,
}

impl TwoBoneSolution {
    /// No change.
    pub const IDENTITY: Self = Self {
        root: Quat::IDENTITY,
        mid: Quat::IDENTITY,
    };
}

/// Rotation about `axis` (unit) that turns `from` onto `to` when both are perpendicular to
/// it (signed, so opposite vectors turn the right way round the axis).
fn twist_about(axis: Vec3, from: Vec3, to: Vec3) -> Quat {
    let angle = from.cross(to).dot(axis).atan2(from.dot(to));
    if angle.is_finite() {
        Quat::from_axis_angle(axis, angle)
    } else {
        Quat::IDENTITY
    }
}

/// `v` without its component along the unit vector `axis`.
fn reject(v: Vec3, axis: Vec3) -> Vec3 {
    v - axis * v.dot(axis)
}

/// Solves a two-bone chain whose joints are at `root`, `mid` and `tip` (world space) so the
/// tip reaches `target`, blended by `weight` (0 = the current pose, 1 = fully on target).
///
/// The middle joint bends in the chain's current plane (so a knee keeps bending forward
/// and an animated elbow keeps its side); with a `pole` (a point the middle joint should
/// point towards, such as a marker in front of the knee) the plane turns to face it. A
/// target out of reach stretches the chain straight towards it, one too close folds it as
/// far as the bone lengths allow; bones never change length.
#[must_use]
pub fn solve_two_bone(
    root: Vec3,
    mid: Vec3,
    tip: Vec3,
    target: Vec3,
    pole: Option<Vec3>,
    weight: f32,
) -> TwoBoneSolution {
    let weight = if weight.is_finite() {
        weight.clamp(0.0, 1.0)
    } else {
        0.0
    };
    if weight <= 0.0
        || !(root.is_finite() && mid.is_finite() && tip.is_finite() && target.is_finite())
    {
        return TwoBoneSolution::IDENTITY;
    }
    let pole = pole.filter(|p| p.is_finite());
    let goal = tip.lerp(target, weight);
    let ab = mid - root;
    let bc = tip - mid;
    let (lab, lbc) = (ab.length(), bc.length());
    let at = goal - root;
    let lat_raw = at.length();
    if lab < EPS || lbc < EPS || lat_raw < EPS {
        return TwoBoneSolution::IDENTITY;
    }
    // Keep the triangle valid: a hair short of straight (so the bend direction survives)
    // and no shorter than the bones can fold.
    let lat = lat_raw.clamp((lab - lbc).abs() + EPS, lab + lbc - EPS * (lab + lbc));
    let interior = |opposite: f32| {
        ((lab * lab + lbc * lbc - opposite * opposite) / (2.0 * lab * lbc))
            .clamp(-1.0, 1.0)
            .acos()
    };
    let old_angle = interior((tip - root).length());
    let new_angle = interior(lat);
    // The bend axis: the chain's own plane, or (straight chain) the plane towards the pole,
    // or any plane containing the chain.
    let mut axis = ab.cross(bc);
    if axis.length_squared() < EPS * EPS * lab * lab * lbc * lbc {
        axis = pole
            .map(|p| ab.cross(p - root))
            .filter(|a| a.length_squared() > EPS * EPS)
            .unwrap_or_else(|| ab.any_orthogonal_vector());
    }
    let axis = axis.normalize();
    let mid_rot = Quat::from_axis_angle(axis, old_angle - new_angle);
    let tip_bent = mid + mid_rot * bc;
    // Swing the bent chain so its tip lies on the line to the goal.
    let swing = Quat::from_rotation_arc((tip_bent - root).normalize(), at / lat_raw);
    let mut root_rot = swing;
    if let Some(pole) = pole {
        let line = at / lat_raw;
        let knee = reject(swing * ab, line);
        let want = reject(pole - root, line);
        if knee.length_squared() > EPS * EPS && want.length_squared() > EPS * EPS {
            let turn = twist_about(line, knee.normalize(), want.normalize());
            root_rot = Quat::IDENTITY.slerp(turn, weight) * swing;
        }
    }
    let solution = TwoBoneSolution {
        root: root_rot.normalize(),
        mid: mid_rot.normalize(),
    };
    if solution.root.is_finite() && solution.mid.is_finite() {
        solution
    } else {
        TwoBoneSolution::IDENTITY
    }
}

/// Turns `from` towards `to` by at most `max_angle` radians (a head that can only turn so
/// far). Both are directions; zero or non-finite input returns `from` unchanged.
#[must_use]
pub fn limit_direction(from: Vec3, to: Vec3, max_angle: f32) -> Vec3 {
    let (Some(f), Some(t)) = (from.try_normalize(), to.try_normalize()) else {
        return from;
    };
    let max_angle = if max_angle.is_finite() {
        max_angle.clamp(0.0, std::f32::consts::PI)
    } else {
        std::f32::consts::PI
    };
    let angle = f.angle_between(t);
    if !angle.is_finite() || angle <= max_angle {
        return t;
    }
    let axis = f
        .cross(t)
        .try_normalize()
        .unwrap_or_else(|| f.any_orthonormal_vector());
    Quat::from_axis_angle(axis, max_angle) * f
}

/// The world-space rotation that turns direction `from` onto `to`, scaled by `amount`
/// (0 = none, 1 = all the way). Identity for zero or non-finite input.
#[must_use]
pub fn aim_rotation(from: Vec3, to: Vec3, amount: f32) -> Quat {
    let (Some(f), Some(t)) = (from.try_normalize(), to.try_normalize()) else {
        return Quat::IDENTITY;
    };
    let amount = if amount.is_finite() {
        amount.clamp(0.0, 1.0)
    } else {
        0.0
    };
    let full = Quat::from_rotation_arc(f, t);
    let q = Quat::IDENTITY.slerp(full, amount).normalize();
    if q.is_finite() { q } else { Quat::IDENTITY }
}

/// The world-space rotation that tilts something standing on `up` onto a surface with
/// `normal` (a foot onto a slope), by at most `max_angle` radians and scaled by `amount`.
#[must_use]
pub fn ground_alignment(up: Vec3, normal: Vec3, max_angle: f32, amount: f32) -> Quat {
    let target = limit_direction(up, normal, max_angle);
    aim_rotation(up, target, amount)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Applies a solution to the chain, as the runtime does with bone rotations.
    fn apply(root: Vec3, mid: Vec3, tip: Vec3, s: TwoBoneSolution) -> (Vec3, Vec3) {
        let mid2 = root + s.root * (mid - root);
        let tip2 = mid2 + s.root * s.mid * (tip - mid);
        (mid2, tip2)
    }

    fn close(a: Vec3, b: Vec3) -> bool {
        a.distance(b) < 1e-3
    }

    // An arm hanging down: shoulder, elbow, wrist, bent slightly forward (+Z).
    const A: Vec3 = Vec3::new(0.0, 2.0, 0.0);
    const B: Vec3 = Vec3::new(0.0, 1.0, 0.1);
    const C: Vec3 = Vec3::new(0.0, 0.0, 0.0);

    #[test]
    fn a_reachable_target_is_reached_and_bones_keep_their_length() {
        for target in [
            Vec3::new(0.5, 1.0, 0.5),
            Vec3::new(-0.8, 2.5, 0.3),
            Vec3::new(0.0, 1.5, 0.0),
            Vec3::new(1.2, 2.0, -0.9),
        ] {
            let s = solve_two_bone(A, B, C, target, None, 1.0);
            let (b, c) = apply(A, B, C, s);
            assert!(close(c, target), "{target}: tip at {c}");
            assert!(((b - A).length() - (B - A).length()).abs() < 1e-4);
            assert!(((c - b).length() - (C - B).length()).abs() < 1e-4);
        }
    }

    #[test]
    fn out_of_reach_stretches_towards_the_target_and_weight_blends() {
        let far = Vec3::new(0.0, 2.0, 10.0);
        let (_, c) = apply(A, B, C, solve_two_bone(A, B, C, far, None, 1.0));
        let reach = (B - A).length() + (C - B).length();
        assert!((c.distance(A) - reach).abs() < 1e-2, "{c}");
        assert!(
            (c - A).normalize().dot(Vec3::Z) > 0.999,
            "points at it: {c}"
        );
        // Half weight goes half way (when reachable).
        let target = Vec3::new(0.6, 0.4, 0.4);
        let (_, half) = apply(A, B, C, solve_two_bone(A, B, C, target, None, 0.5));
        assert!(close(half, C.lerp(target, 0.5)), "{half}");
        assert_eq!(
            solve_two_bone(A, B, C, target, None, 0.0),
            TwoBoneSolution::IDENTITY
        );
    }

    #[test]
    fn the_pole_chooses_where_the_middle_joint_points() {
        let target = Vec3::new(0.0, 0.8, 0.0);
        for pole in [Vec3::new(5.0, 1.0, 0.0), Vec3::new(0.0, 1.0, -5.0)] {
            let s = solve_two_bone(A, B, C, target, Some(pole), 1.0);
            let (b, c) = apply(A, B, C, s);
            assert!(close(c, target), "{c}");
            let line = (target - A).normalize();
            let knee = reject(b - A, line).normalize();
            let want = reject(pole - A, line).normalize();
            assert!(knee.dot(want) > 0.999, "pole {pole}: knee {b}");
        }
        // A straight chain bends towards the pole too.
        let straight = solve_two_bone(
            A,
            Vec3::new(0.0, 1.0, 0.0),
            C,
            Vec3::new(0.0, 0.6, 0.0),
            Some(Vec3::new(0.0, 1.0, 3.0)),
            1.0,
        );
        let (b, _) = apply(A, Vec3::new(0.0, 1.0, 0.0), C, straight);
        assert!(b.z > 0.2, "{b}");
    }

    #[test]
    fn without_a_pole_the_bend_keeps_its_side() {
        // The elbow bends towards +Z in the pose; it still does with the hand raised.
        let (b, _) = apply(
            A,
            B,
            C,
            solve_two_bone(A, B, C, Vec3::new(0.0, 1.2, 0.0), None, 1.0),
        );
        assert!(b.z > 0.3, "{b}");
    }

    #[test]
    fn garbage_leaves_the_pose_alone() {
        let nan = Vec3::splat(f32::NAN);
        for s in [
            solve_two_bone(A, A, C, Vec3::ONE, None, 1.0),
            solve_two_bone(A, B, C, nan, None, 1.0),
            solve_two_bone(A, B, C, A, None, 1.0),
            solve_two_bone(A, B, C, Vec3::ONE, None, f32::NAN),
        ] {
            assert_eq!(s, TwoBoneSolution::IDENTITY);
        }
        let s = solve_two_bone(A, B, C, Vec3::ONE, Some(nan), 1.0);
        assert!(s.root.is_finite() && s.mid.is_finite());
    }

    #[test]
    fn directions_turn_within_their_limit() {
        let turned = limit_direction(Vec3::Z, Vec3::X, 30f32.to_radians());
        assert!((turned.angle_between(Vec3::Z) - 30f32.to_radians()).abs() < 1e-4);
        assert!(turned.x > 0.0);
        assert!(close(limit_direction(Vec3::Z, Vec3::Y, 2.0), Vec3::Y));
        // Straight behind still turns (round some axis).
        let back = limit_direction(Vec3::Z, Vec3::NEG_Z, 0.5);
        assert!((back.angle_between(Vec3::Z) - 0.5).abs() < 1e-4);
        assert_eq!(limit_direction(Vec3::ZERO, Vec3::X, 1.0), Vec3::ZERO);

        let q = aim_rotation(Vec3::Z, Vec3::X, 1.0);
        assert!(close(q * Vec3::Z, Vec3::X));
        let half = aim_rotation(Vec3::Z, Vec3::X, 0.5);
        assert!(((half * Vec3::Z).angle_between(Vec3::Z) - 45f32.to_radians()).abs() < 1e-4);
        assert_eq!(aim_rotation(Vec3::Z, Vec3::ZERO, 1.0), Quat::IDENTITY);

        let slope = Vec3::new(0.0, 1.0, 1.0).normalize();
        let tilt = ground_alignment(Vec3::Y, slope, 20f32.to_radians(), 1.0);
        assert!(((tilt * Vec3::Y).angle_between(Vec3::Y) - 20f32.to_radians()).abs() < 1e-4);
    }
}
