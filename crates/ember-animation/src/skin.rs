//! Skinning math: inverse-bind validation and joint palettes.
//!
//! A skinned vertex is transformed by `Σ wᵢ · Mᵢ`, where the palette matrix of joint `i` is
//! `inverse(mesh_world) · joint_worldᵢ · inverse_bindᵢ`. Expressing the palette relative to the
//! mesh node keeps the renderer's per-draw model matrix, culling and normal matrix meaningful,
//! and makes the bind pose produce exactly the identity palette.
//!
//! Inverse-bind matrices come from asset files, so they are validated (finite, invertible)
//! before use; a missing joint (an entity destroyed mid-animation) falls back to the identity,
//! which leaves its vertices in the bind pose instead of collapsing them to the origin.

use glam::Mat4;

/// Largest number of joints per skin (joint indices are 16-bit on the GPU).
pub const MAX_JOINTS: usize = 1 << 16;

/// Problems with a skin definition.
#[derive(Clone, Debug, PartialEq, thiserror::Error)]
pub enum SkinError {
    /// The skin lists no joints.
    #[error("skin has no joints")]
    NoJoints,
    /// More joints than [`MAX_JOINTS`].
    #[error("skin has {0} joints (limit {MAX_JOINTS})")]
    TooManyJoints(usize),
    /// The inverse-bind matrix count differs from the joint count.
    #[error("skin has {joints} joints but {matrices} inverse bind matrices")]
    MatrixCount {
        /// Joint count.
        joints: usize,
        /// Matrix count.
        matrices: usize,
    },
    /// An inverse-bind matrix contains NaN or infinity.
    #[error("inverse bind matrix {0} is not finite")]
    NonFinite(usize),
    /// An inverse-bind matrix cannot be inverted (a degenerate bind pose).
    #[error("inverse bind matrix {0} is not invertible")]
    Singular(usize),
    /// A vertex references a joint the skin does not have.
    #[error("vertex joint index {index} is out of range for a skin with {joints} joints")]
    JointIndexOutOfRange {
        /// Largest joint index used by the mesh.
        index: usize,
        /// Joint count of the skin.
        joints: usize,
    },
}

/// Checks a skin's inverse-bind matrices for `joint_count` joints.
pub fn validate_inverse_binds(joint_count: usize, matrices: &[Mat4]) -> Result<(), SkinError> {
    if joint_count == 0 {
        return Err(SkinError::NoJoints);
    }
    if joint_count > MAX_JOINTS {
        return Err(SkinError::TooManyJoints(joint_count));
    }
    if matrices.len() != joint_count {
        return Err(SkinError::MatrixCount {
            joints: joint_count,
            matrices: matrices.len(),
        });
    }
    for (i, m) in matrices.iter().enumerate() {
        if !m.is_finite() {
            return Err(SkinError::NonFinite(i));
        }
        if !is_invertible(m) {
            return Err(SkinError::Singular(i));
        }
    }
    Ok(())
}

/// Checks that the largest joint index a mesh uses exists in a skin of `joint_count` joints.
pub fn validate_joint_indices(max_index: usize, joint_count: usize) -> Result<(), SkinError> {
    if max_index >= joint_count {
        return Err(SkinError::JointIndexOutOfRange {
            index: max_index,
            joints: joint_count,
        });
    }
    Ok(())
}

/// Returns `true` when `m` is finite and its determinant is far enough from zero for its
/// inverse to be meaningful.
#[must_use]
pub fn is_invertible(m: &Mat4) -> bool {
    let det = m.determinant();
    det.is_finite() && det.abs() > 1e-12
}

/// Appends the joint palette of one skinned mesh to `out`:
/// `inverse(mesh_world) · joint_world[i] · inverse_bind[i]`.
///
/// `joint_world[i]` is `None` for joints that no longer exist; their palette entry is the
/// identity (bind pose). When `mesh_world` is not invertible, or a result is not finite, the
/// affected entries are the identity as well, so the output never contains NaN.
pub fn joint_palette(
    mesh_world: &Mat4,
    joint_world: &[Option<Mat4>],
    inverse_bind: &[Mat4],
    out: &mut Vec<Mat4>,
) {
    let count = joint_world.len().min(inverse_bind.len());
    let start = out.len();
    out.resize(start + count, Mat4::IDENTITY);
    joint_palette_into(
        mesh_world,
        inverse_bind,
        |i| joint_world.get(i).copied().flatten(),
        &mut out[start..],
    );
}

/// [`joint_palette`] into a slice of the palette's length, with the joints' world matrices
/// read on demand (`joint_world(i)`, `None` for a joint that no longer exists): hosts that
/// pose many skins in parallel give each one its own slice of a shared palette buffer.
/// `joint_world` is called once per joint, in order, so it may keep state (a cache of the
/// joints' handles). Entries past `inverse_bind.len()` are the identity.
pub fn joint_palette_into(
    mesh_world: &Mat4,
    inverse_bind: &[Mat4],
    mut joint_world: impl FnMut(usize) -> Option<Mat4>,
    out: &mut [Mat4],
) {
    if !is_invertible(mesh_world) {
        out.fill(Mat4::IDENTITY);
        return;
    }
    let to_mesh = mesh_world.inverse();
    for (i, slot) in out.iter_mut().enumerate() {
        let m = match (joint_world(i), inverse_bind.get(i)) {
            (Some(world), Some(bind)) => to_mesh * world * *bind,
            _ => Mat4::IDENTITY,
        };
        *slot = if m.is_finite() { m } else { Mat4::IDENTITY };
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use glam::{Quat, Vec3};

    #[test]
    fn bind_pose_gives_the_identity_palette() {
        let mesh = Mat4::from_translation(Vec3::new(5.0, 0.0, 0.0));
        let joints = [
            mesh * Mat4::from_translation(Vec3::Y),
            mesh * Mat4::from_rotation_translation(
                Quat::from_rotation_z(0.4),
                Vec3::new(0.0, 2.0, 0.0),
            ),
        ];
        let binds: Vec<Mat4> = joints
            .iter()
            .map(|j| (mesh.inverse() * *j).inverse())
            .collect();
        validate_inverse_binds(2, &binds).unwrap();
        let mut out = Vec::new();
        joint_palette(&mesh, &joints.map(Some), &binds, &mut out);
        assert_eq!(out.len(), 2);
        for m in out {
            assert!(m.abs_diff_eq(Mat4::IDENTITY, 1e-5), "{m:?}");
        }
    }

    #[test]
    fn posed_joint_moves_its_vertices() {
        let binds = [Mat4::IDENTITY, Mat4::from_translation(-Vec3::Y)];
        let posed = [
            Some(Mat4::IDENTITY),
            Some(Mat4::from_rotation_translation(
                Quat::from_rotation_z(std::f32::consts::FRAC_PI_2),
                Vec3::Y,
            )),
        ];
        let mut out = Vec::new();
        joint_palette(&Mat4::IDENTITY, &posed, &binds, &mut out);
        // A vertex at (0, 2, 0) bound to joint 1 rotates about the joint at y = 1.
        let p = out[1].transform_point3(Vec3::new(0.0, 2.0, 0.0));
        assert!(p.abs_diff_eq(Vec3::new(-1.0, 1.0, 0.0), 1e-5), "{p}");
    }

    #[test]
    fn missing_joints_and_degenerate_meshes_fall_back_to_identity() {
        let binds = [Mat4::IDENTITY; 3];
        let mut out = Vec::new();
        joint_palette(
            &Mat4::IDENTITY,
            &[Some(Mat4::from_translation(Vec3::X)), None, Some(Mat4::NAN)],
            &binds,
            &mut out,
        );
        assert_eq!(out[1], Mat4::IDENTITY);
        assert_eq!(out[2], Mat4::IDENTITY);
        assert!(out[0].abs_diff_eq(Mat4::from_translation(Vec3::X), 1e-6));
        out.clear();
        joint_palette(&Mat4::ZERO, &[Some(Mat4::IDENTITY); 3], &binds, &mut out);
        assert_eq!(out, vec![Mat4::IDENTITY; 3]);
        // Mismatched lengths use the shorter one.
        out.clear();
        joint_palette(&Mat4::IDENTITY, &[Some(Mat4::IDENTITY)], &binds, &mut out);
        assert_eq!(out.len(), 1);
    }

    #[test]
    fn palettes_into_slices_match_appended_ones() {
        let mesh = Mat4::from_scale_rotation_translation(
            Vec3::splat(0.5),
            Quat::from_rotation_y(0.7),
            Vec3::new(1.0, 2.0, 3.0),
        );
        let joints = [
            Some(Mat4::from_translation(Vec3::X)),
            None,
            Some(Mat4::from_rotation_z(1.1)),
        ];
        let binds = [
            Mat4::IDENTITY,
            Mat4::from_translation(Vec3::Y),
            Mat4::from_translation(-Vec3::Z),
        ];
        let mut appended = vec![Mat4::ZERO];
        joint_palette(&mesh, &joints, &binds, &mut appended);
        let mut slice = [Mat4::ZERO; 4];
        joint_palette_into(
            &mesh,
            &binds,
            |i| joints.get(i).copied().flatten(),
            &mut slice,
        );
        assert_eq!(appended[1..], slice[..3]);
        // Past the inverse binds, and for a degenerate mesh, the identity.
        assert_eq!(slice[3], Mat4::IDENTITY);
        joint_palette_into(&Mat4::ZERO, &binds, |i| joints[i], &mut slice[..3]);
        assert_eq!(slice[..3], [Mat4::IDENTITY; 3]);
    }

    #[test]
    fn invalid_skins_are_reported() {
        assert_eq!(validate_inverse_binds(0, &[]), Err(SkinError::NoJoints));
        assert_eq!(
            validate_inverse_binds(2, &[Mat4::IDENTITY]),
            Err(SkinError::MatrixCount {
                joints: 2,
                matrices: 1
            })
        );
        assert_eq!(
            validate_inverse_binds(2, &[Mat4::IDENTITY, Mat4::NAN]),
            Err(SkinError::NonFinite(1))
        );
        assert_eq!(
            validate_inverse_binds(1, &[Mat4::from_scale(Vec3::new(1.0, 0.0, 1.0))]),
            Err(SkinError::Singular(0))
        );
        assert_eq!(
            validate_inverse_binds(MAX_JOINTS + 1, &[]),
            Err(SkinError::TooManyJoints(MAX_JOINTS + 1))
        );
        assert!(validate_joint_indices(2, 3).is_ok());
        assert_eq!(
            validate_joint_indices(3, 3),
            Err(SkinError::JointIndexOutOfRange {
                index: 3,
                joints: 3
            })
        );
        assert!(
            SkinError::Singular(4)
                .to_string()
                .contains("not invertible")
        );
    }
}
