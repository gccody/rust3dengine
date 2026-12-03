//! Lining objects up: align to the active object, distribute evenly,
//! snap origins to the grid, and set objects down on the surface below
//! them, turned to its slope.
//!
//! Level designers do these many times an hour, from the menu, the command
//! palette and automation alike, so they live here as one operation
//! ([`EditorCore::arrange`]) that the GUI commands and `level.arrange`
//! share. Every arrangement is one undo step and moves the selection's top
//! level objects (children travel with their parents).

use ember_runtime::core::EntityId;
use ember_runtime::core::glam::{Quat, Vec3};

use super::level::{move_rigid, orientation};
use super::{EditorCore, EditorResult, invalid};
use crate::snapping::surface_placement;

/// How to arrange objects.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Arrange {
    /// Give every object the first object's origin coordinate on the axis
    /// (0 = X, 1 = Y, 2 = Z).
    Align(usize),
    /// Space the objects' origins evenly along the axis between the two
    /// outermost ones.
    Distribute(usize),
    /// Round each object's origin (its pivot) to the grid of this step on
    /// every axis.
    SnapToGrid(f32),
    /// Move each object down (or up) until the lowest point of its
    /// geometry rests on the surface under its pivot, turned so its up
    /// axis follows the surface normal.
    AlignToSurface,
}

impl Arrange {
    /// Parses the RPC name (`align_x`, `distribute_y`, `snap_to_grid`,
    /// `align_to_surface`); `step` is the grid step of `snap_to_grid`.
    pub fn from_name(name: &str, step: Option<f32>) -> Option<Arrange> {
        let axis = |c: &str| match c {
            "x" => Some(0),
            "y" => Some(1),
            "z" => Some(2),
            _ => None,
        };
        if let Some(a) = name.strip_prefix("align_").and_then(axis) {
            return Some(Arrange::Align(a));
        }
        if let Some(a) = name.strip_prefix("distribute_").and_then(axis) {
            return Some(Arrange::Distribute(a));
        }
        match name {
            "snap_to_grid" => Some(Arrange::SnapToGrid(step.unwrap_or(1.0))),
            "align_to_surface" => Some(Arrange::AlignToSurface),
            _ => None,
        }
    }

    /// Undo label.
    pub fn label(self) -> &'static str {
        match self {
            Arrange::Align(_) => "Align",
            Arrange::Distribute(_) => "Distribute",
            Arrange::SnapToGrid(_) => "Snap to grid",
            Arrange::AlignToSurface => "Align to surface",
        }
    }

    /// The smallest number of objects the arrangement needs.
    pub fn min_objects(self) -> usize {
        match self {
            Arrange::Align(_) | Arrange::Distribute(_) => 2,
            Arrange::SnapToGrid(_) | Arrange::AlignToSurface => 1,
        }
    }
}

/// Where each origin goes when `positions` are distributed evenly along
/// `axis` between the outermost two (the order along the axis is kept).
pub fn distributed(positions: &[Vec3], axis: usize) -> Vec<Vec3> {
    if positions.len() < 2 || axis > 2 {
        return positions.to_vec();
    }
    let mut order: Vec<usize> = (0..positions.len()).collect();
    order.sort_by(|&a, &b| positions[a][axis].total_cmp(&positions[b][axis]));
    let lo = positions[order[0]][axis];
    let hi = positions[order[order.len() - 1]][axis];
    let n = (positions.len() - 1) as f32;
    let mut out = positions.to_vec();
    for (rank, &i) in order.iter().enumerate() {
        out[i][axis] = lo + (hi - lo) * rank as f32 / n;
    }
    out
}

/// `p` rounded to the grid of `step` on every axis.
pub fn snapped_to_grid(p: Vec3, step: f32) -> Vec3 {
    (p / step).round() * step
}

impl EditorCore {
    /// Arranges the objects `ids` (their top level; the first id is the
    /// active object [`Arrange::Align`] lines up with). One undo step.
    /// Returns how many objects moved.
    pub fn arrange(&mut self, ids: &[EntityId], op: Arrange) -> EditorResult<usize> {
        if let Arrange::SnapToGrid(step) = op
            && !(step.is_finite() && step >= crate::snapping::MIN_SNAP_STEP && step <= 1e4)
        {
            return Err(invalid(format!(
                "the grid step must be within {}..=10000 (got {step})",
                crate::snapping::MIN_SNAP_STEP
            )));
        }
        if matches!(op, Arrange::Align(a) | Arrange::Distribute(a) if a > 2) {
            return Err(invalid("the axis must be 0 (X), 1 (Y) or 2 (Z)"));
        }
        let mut roots = self.checked_roots(ids)?;
        // The active object leads (top_level keeps the given order, but
        // make sure a selected child's root counts as active).
        let world = self.active_world();
        let contains = |root: EntityId, id: EntityId| {
            let mut cur = Some(id);
            while let Some(c) = cur {
                if c == root {
                    return true;
                }
                cur = world.parent(c);
            }
            false
        };
        if let Some(first) = ids.first()
            && let Some(i) = roots.iter().position(|r| contains(*r, *first))
        {
            let lead = roots.remove(i);
            roots.insert(0, lead);
        }
        if roots.len() < op.min_objects() {
            return Err(invalid(format!(
                "{} needs at least {} objects",
                op.label(),
                op.min_objects()
            )));
        }
        // Plans: (root, pivot now, pivot after, turn).
        let world = self.active_world();
        let origins: Vec<Vec3> = roots
            .iter()
            .map(|&r| world.compute_global_transform(r).translation())
            .collect();
        let plans: Vec<(EntityId, Vec3, Vec3, Quat)> = match op {
            Arrange::Align(axis) => {
                let target = origins[0][axis];
                roots
                    .iter()
                    .zip(&origins)
                    .map(|(&r, &p)| {
                        let mut q = p;
                        q[axis] = target;
                        (r, p, q, Quat::IDENTITY)
                    })
                    .collect()
            }
            Arrange::Distribute(axis) => roots
                .iter()
                .zip(origins.iter().zip(distributed(&origins, axis)))
                .map(|(&r, (&p, q))| (r, p, q, Quat::IDENTITY))
                .collect(),
            Arrange::SnapToGrid(step) => roots
                .iter()
                .zip(&origins)
                .map(|(&r, &p)| (r, p, snapped_to_grid(p, step), Quat::IDENTITY))
                .collect(),
            Arrange::AlignToSurface => {
                let mut plans = Vec::new();
                for (&r, &pivot) in roots.iter().zip(&origins) {
                    let points: Vec<Vec3> = self.subtree_vertices(&[r]);
                    let bottom = points
                        .iter()
                        .map(|p| p.y)
                        .fold(f32::INFINITY, f32::min)
                        .min(pivot.y);
                    // From just above the object's lowest point, straight
                    // down, past every object being arranged.
                    let origin = Vec3::new(pivot.x, bottom + 0.05, pivot.z);
                    let Some(hit) = self.raycast_surface(origin, Vec3::NEG_Y, &roots, true) else {
                        continue;
                    };
                    let rot = orientation(self.active_world(), Some(r));
                    let local: Vec<Vec3> = points.iter().map(|p| *p - pivot).collect();
                    let (pos, new_rot) =
                        surface_placement(hit.point, hit.normal, rot, true, &local);
                    let turn = (new_rot * rot.inverse()).normalize();
                    plans.push((r, pivot, pos, turn));
                }
                plans
            }
        };
        let moved: Vec<(EntityId, Vec3, Vec3, Quat)> = plans
            .into_iter()
            .filter(|(_, a, b, turn)| {
                b.is_finite()
                    && (a.distance_squared(*b) > 1e-12
                        || turn.angle_between(Quat::IDENTITY) > crate::snapping::NO_TURN)
            })
            .collect();
        if moved.is_empty() {
            return Ok(0);
        }
        let label = format!("{} {}", op.label(), self.selection_label(&roots));
        self.edit(&label, |w, _| {
            for (r, from, to, turn) in &moved {
                move_rigid(w, &[*r], *from, *to, *turn);
            }
            w.update_global_transforms();
            Ok(())
        })?;
        Ok(moved.len())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ember_runtime::core::{Material, MeshRenderer, Primitive, Transform};

    fn project() -> (tempfile::TempDir, EditorCore) {
        let dir = tempfile::tempdir().unwrap();
        let mut core = EditorCore::open(dir.path(), true).unwrap();
        core.new_scene("scenes/empty.scene.ron", "Empty").unwrap();
        (dir, core)
    }

    fn cube(core: &mut EditorCore, name: &str, t: Transform) -> EntityId {
        let id = core.create_entity(name, None, Some(t)).unwrap();
        core.edit("mesh", |w, _| {
            w.insert(
                id,
                MeshRenderer::primitive(Primitive::Cube, Material::default()),
            )
            .map_err(|e| invalid(e.to_string()))
        })
        .unwrap();
        id
    }

    fn pos(core: &EditorCore, id: EntityId) -> Vec3 {
        core.world.compute_global_transform(id).translation()
    }

    #[test]
    fn names_parse() {
        assert_eq!(Arrange::from_name("align_y", None), Some(Arrange::Align(1)));
        assert_eq!(
            Arrange::from_name("distribute_z", None),
            Some(Arrange::Distribute(2))
        );
        assert_eq!(
            Arrange::from_name("snap_to_grid", Some(0.5)),
            Some(Arrange::SnapToGrid(0.5))
        );
        assert_eq!(
            Arrange::from_name("align_to_surface", None),
            Some(Arrange::AlignToSurface)
        );
        assert_eq!(Arrange::from_name("align_w", None), None);
        assert_eq!(Arrange::from_name("spin", None), None);
    }

    #[test]
    fn distributing_keeps_the_order_and_the_ends() {
        let p = [
            Vec3::new(0.0, 4.0, 0.0),
            Vec3::new(1.0, 0.0, 0.0),
            Vec3::new(2.0, 1.0, 0.0),
        ];
        let d = distributed(&p, 1);
        assert_eq!(d[0].y, 4.0);
        assert_eq!(d[1].y, 0.0);
        assert_eq!(d[2].y, 2.0);
        assert_eq!(d[2].x, 2.0, "other axes untouched");
        assert_eq!(distributed(&p[..1], 1), p[..1].to_vec());
    }

    #[test]
    fn align_distribute_and_snap_are_single_undo_steps() {
        let (_d, mut core) = project();
        let a = cube(
            &mut core,
            "A",
            Transform::from_translation(Vec3::new(0.0, 0.3, 0.0)),
        );
        let b = cube(
            &mut core,
            "B",
            Transform::from_translation(Vec3::new(2.0, 3.1, 1.0)),
        );
        let c = cube(
            &mut core,
            "C",
            Transform::from_translation(Vec3::new(4.0, 1.0, 2.0)),
        );
        let before = core.history.undo_len();
        assert_eq!(core.arrange(&[a, b, c], Arrange::Distribute(1)).unwrap(), 1);
        assert!((pos(&core, c).y - 1.7).abs() < 1e-5, "{}", pos(&core, c));
        assert_eq!(core.history.undo_len(), before + 1);
        core.arrange(&[b, a, c], Arrange::Align(1)).unwrap();
        for id in [a, b, c] {
            assert!((pos(&core, id).y - 3.1).abs() < 1e-5, "B is active");
        }
        core.arrange(&[a, b, c], Arrange::SnapToGrid(0.5)).unwrap();
        assert!(pos(&core, b).abs_diff_eq(Vec3::new(2.0, 3.0, 1.0), 1e-5));
        core.undo().unwrap();
        assert!((pos(&core, b).y - 3.1).abs() < 1e-5);
        // Nothing to do: no step.
        let n = core.history.undo_len();
        assert_eq!(core.arrange(&[a], Arrange::SnapToGrid(0.1)).unwrap(), 0);
        assert_eq!(core.history.undo_len(), n);
        // Bad input.
        assert!(core.arrange(&[a], Arrange::Align(1)).is_err(), "needs two");
        assert!(core.arrange(&[a, b], Arrange::Align(3)).is_err());
        assert!(core.arrange(&[a], Arrange::SnapToGrid(f32::NAN)).is_err());
        assert!(core.arrange(&[a], Arrange::SnapToGrid(0.0)).is_err());
        assert!(
            core.arrange(&[EntityId(9999)], Arrange::AlignToSurface)
                .is_err()
        );
        assert!(core.arrange(&[], Arrange::AlignToSurface).is_err());
    }

    #[test]
    fn aligning_to_a_surface_rests_on_it_and_follows_its_slope() {
        let (_d, mut core) = project();
        // A ramp-like slab tilted 20° about X under a crate floating above.
        let mut slab = Transform::from_translation(Vec3::new(0.0, 1.0, 0.0));
        slab.rotation = Quat::from_rotation_x(20f32.to_radians());
        slab.scale = Vec3::new(6.0, 0.2, 6.0);
        cube(&mut core, "Slab", slab);
        let crate_id = cube(
            &mut core,
            "Crate",
            Transform::from_translation(Vec3::new(0.0, 5.0, 0.0)),
        );
        // One on the plain ground too.
        let low = cube(
            &mut core,
            "Low",
            Transform::from_translation(Vec3::new(10.0, 3.0, 0.0)),
        );
        assert_eq!(
            core.arrange(&[crate_id, low], Arrange::AlignToSurface)
                .unwrap(),
            2
        );
        let up = core
            .world
            .compute_global_transform(crate_id)
            .to_transform()
            .rotation
            * Vec3::Y;
        let normal = slab.rotation * Vec3::Y;
        assert!(up.abs_diff_eq(normal, 1e-3), "{up} vs {normal}");
        // Resting on the slab: its lowest corner touches the slab's top.
        let p = pos(&core, crate_id);
        assert!(p.y > 1.0 && p.y < 2.5, "{p}");
        let low_p = pos(&core, low);
        assert!(
            low_p.abs_diff_eq(Vec3::new(10.0, 0.5, 0.0), 1e-3),
            "on the ground: {low_p}"
        );
    }
}
