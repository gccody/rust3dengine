//! Brush-style editing of box pieces: resizing one face to an exact size
//! while the opposite face stays put, and extruding a face into a new block
//! attached to it.
//!
//! Level designers block out with boxes the way Hammer, Unreal's BSP
//! brushes or ProBuilder work: grab a face, pull it, get a longer box or a
//! new box growing out of that face. Scaling alone grows a box from its
//! centre (both ends move), and a typed scale is a factor, not a length. The
//! scene view drives these with the resize tool (drag a face; Shift+drag
//! extrudes) and an exact-size field; RPC clients call the same
//! [`EditorCore`] methods.
//!
//! Faces are numbered like the resize gizmo's: 0 = +X, 1 = -X, 2 = +Y,
//! 3 = -Y, 4 = +Z, 5 = -Z, in the object's local space.

use ember_runtime::core::glam::{Affine3A, Vec3};
use ember_runtime::core::{EntityId, MeshRenderer, MeshSource, Name, Primitive, Transform, World};

use super::{EditorCore, EditorResult, invalid, unique_copy_name};

/// Smallest size a resized face or an extrusion may have (metres).
pub const MIN_BRUSH_SIZE: f32 = 0.01;
/// Largest size a resized face or an extrusion may have (metres).
pub const MAX_BRUSH_SIZE: f32 = 10_000.0;

/// The face index (0..6) of a face name: `"+x"`, `"-x"`, `"+y"`, `"-y"`,
/// `"+z"`, `"-z"` (any case; `x` alone means `+x`).
pub fn face_index(name: &str) -> Option<u8> {
    match name.trim().to_ascii_lowercase().as_str() {
        "+x" | "x" => Some(0),
        "-x" => Some(1),
        "+y" | "y" => Some(2),
        "-y" => Some(3),
        "+z" | "z" => Some(4),
        "-z" => Some(5),
        _ => None,
    }
}

/// The outward local normal of face `f`.
pub fn face_normal(f: u8) -> Vec3 {
    crate::gizmo::face_normal(f)
}

/// The centre of face `f` of the local box `(lo, hi)`.
fn face_centre(lo: Vec3, hi: Vec3, f: u8) -> Vec3 {
    let mut c = (lo + hi) * 0.5;
    let ax = (f / 2) as usize;
    c[ax] = if f.is_multiple_of(2) { hi[ax] } else { lo[ax] };
    c
}

/// The parent's world transform of `id` (identity at the root).
fn parent_world(world: &World, id: EntityId) -> Affine3A {
    world
        .parent(id)
        .map(|p| world.compute_global_transform(p).0)
        .unwrap_or(Affine3A::IDENTITY)
}

/// The world size of face `f`'s axis of an object whose mesh spans the
/// local box `(lo, hi)`.
pub fn face_size(world: &World, id: EntityId, (lo, hi): (Vec3, Vec3), f: u8) -> f32 {
    let m = world.compute_global_transform(id).0;
    let ax = (f / 2) as usize;
    let mut span = Vec3::ZERO;
    span[ax] = hi[ax] - lo[ax];
    m.transform_vector3(span).length()
}

/// `id`'s local transform once the axis of face `f` measures `size` in the
/// world while the opposite face stays where it is (the mesh spans the
/// local box `(lo, hi)`). `None` for a flat box or an invalid size.
pub fn face_resized(
    world: &World,
    id: EntityId,
    (lo, hi): (Vec3, Vec3),
    f: u8,
    size: f32,
) -> Option<Transform> {
    if f > 5 || !size.is_finite() {
        return None;
    }
    let size = size.clamp(MIN_BRUSH_SIZE, MAX_BRUSH_SIZE);
    let local = *world.get::<Transform>(id)?;
    let current = face_size(world, id, (lo, hi), f);
    if !(current.is_finite() && current > 1e-6) {
        return None;
    }
    let ax = (f / 2) as usize;
    let parent = parent_world(world, id);
    let opposite = face_centre(lo, hi, f ^ 1);
    let fixed = (parent * local.to_affine()).transform_point3(opposite);
    let mut out = local;
    out.scale[ax] *= size / current;
    let moved = (parent * out.to_affine()).transform_point3(opposite);
    out.translation += parent.inverse().transform_vector3(fixed - moved);
    (out.translation.is_finite() && out.scale.is_finite()).then_some(out)
}

/// Adds a copy of the box `id` (no children) that grows `thickness` out of
/// its face `f`: same cross-section, orientation, material and physics,
/// flush against the face. Works on the world directly so a caller can
/// make it part of a longer edit (a drag); returns the new entity.
pub(crate) fn extrude_in_world(
    world: &mut World,
    id: EntityId,
    bounds: (Vec3, Vec3),
    f: u8,
    thickness: f32,
) -> EditorResult<EntityId> {
    if f > 5 {
        return Err(invalid(format!("face {f} does not exist (0..=5)")));
    }
    if !world.contains(id) {
        return Err(invalid(format!("entity {id} does not exist")));
    }
    if !world.children(id).is_empty() {
        return Err(invalid(format!(
            "'{}' has children: extrude works on a single box (blockout pieces resize with their handles)",
            world.name(id)
        )));
    }
    let size = face_size(world, id, bounds, f);
    if !(size.is_finite() && size > 1e-6) {
        return Err(invalid("the box is flat along that face"));
    }
    let (lo, hi) = bounds;
    let parent = parent_world(world, id);
    let start = *world
        .get::<Transform>(id)
        .ok_or_else(|| invalid("the object has no transform"))?;
    let m = parent * start.to_affine();
    // The copy's far (opposite) face lands on the original's face.
    let face = m.transform_point3(face_centre(lo, hi, f));
    let opposite = face_centre(lo, hi, f ^ 1);
    let ax = (f / 2) as usize;
    let thickness = thickness.clamp(MIN_BRUSH_SIZE, MAX_BRUSH_SIZE);
    let mut t = start;
    t.scale[ax] *= thickness / size;
    let at = (parent * t.to_affine()).transform_point3(opposite);
    t.translation += parent.inverse().transform_vector3(face - at);
    if !(t.translation.is_finite() && t.scale.is_finite()) {
        return Err(invalid("the extrusion does not fit in the world"));
    }
    let copy = world.duplicate(id).map_err(|e| invalid(e.to_string()))?;
    let name = world.name(id);
    let base = if name.is_empty() {
        "Block".to_string()
    } else {
        name
    };
    world
        .insert(copy, Name(unique_copy_name(world, &base)))
        .and_then(|_| world.insert(copy, t))
        .map_err(|e| invalid(e.to_string()))?;
    Ok(copy)
}

/// The local box of a unit cube (what a box brush is).
pub const CUBE_BOUNDS: (Vec3, Vec3) = (Vec3::splat(-0.5), Vec3::splat(0.5));

/// Is `id` a box brush: a visible cube primitive without children?
pub fn is_box(world: &World, id: EntityId) -> bool {
    world.children(id).is_empty()
        && world
            .get::<MeshRenderer>(id)
            .is_some_and(|m| matches!(m.mesh, MeshSource::Primitive(Primitive::Cube)))
}

impl EditorCore {
    /// Resizes face `f` (0 = +X, 1 = -X, 2 = +Y, 3 = -Y, 4 = +Z, 5 = -Z,
    /// local) of the mesh object `id` so that axis measures `size` metres
    /// in the world, keeping the opposite face in place. One undo step.
    pub fn resize_face(&mut self, id: EntityId, f: u8, size: f32) -> EditorResult<Transform> {
        if f > 5 {
            return Err(invalid(format!("face {f} does not exist (0..=5)")));
        }
        if !(size.is_finite() && (MIN_BRUSH_SIZE..=MAX_BRUSH_SIZE).contains(&size)) {
            return Err(invalid(format!(
                "size must be between {MIN_BRUSH_SIZE} and {MAX_BRUSH_SIZE} m"
            )));
        }
        let bounds = self
            .own_mesh_bounds(id)
            .ok_or_else(|| invalid(format!("entity {id} has no mesh to resize")))?;
        let name = self.active_world().name(id);
        self.edit(&format!("Resize {name}"), |w, _| {
            let t = face_resized(w, id, bounds, f, size)
                .ok_or_else(|| invalid("the object is flat along that face"))?;
            w.insert(id, t).map_err(|e| invalid(e.to_string()))?;
            Ok(t)
        })
    }

    /// Extrudes face `f` of the box `id` (a cube primitive without
    /// children) into a new box `distance` metres thick attached to it, and
    /// returns it. One undo step.
    pub fn extrude_face(&mut self, id: EntityId, f: u8, distance: f32) -> EditorResult<EntityId> {
        if !(distance.is_finite() && (MIN_BRUSH_SIZE..=MAX_BRUSH_SIZE).contains(&distance)) {
            return Err(invalid(format!(
                "distance must be between {MIN_BRUSH_SIZE} and {MAX_BRUSH_SIZE} m"
            )));
        }
        if !self.active_world().contains(id) {
            return Err(invalid(format!("entity {id} does not exist")));
        }
        if !is_box(self.active_world(), id) {
            return Err(invalid(format!(
                "'{}' is not a box: extrude works on cubes (platforms, walls made of cubes)",
                self.active_world().name(id)
            )));
        }
        let name = self.active_world().name(id);
        self.edit(&format!("Extrude {name}"), |w, _| {
            extrude_in_world(w, id, CUBE_BOUNDS, f, distance)
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ember_runtime::core::glam::Quat;

    fn project() -> (tempfile::TempDir, EditorCore) {
        let dir = tempfile::tempdir().unwrap();
        let core = EditorCore::open(dir.path(), true).unwrap();
        (dir, core)
    }

    fn platform(core: &mut EditorCore, t: Transform) -> EntityId {
        let id = core.create_entity("Platform", None, Some(t)).unwrap();
        core.edit("mesh", |w, _| {
            w.insert(
                id,
                MeshRenderer::primitive(Primitive::Cube, Default::default()),
            )
            .map_err(|e| invalid(e.to_string()))
        })
        .unwrap();
        id
    }

    fn world_box(core: &EditorCore, id: EntityId) -> (Vec3, Vec3) {
        let m = core.world.compute_global_transform(id).0;
        let pts: Vec<Vec3> = (0..8)
            .map(|i| {
                m.transform_point3(Vec3::new(
                    if i & 1 == 0 { -0.5 } else { 0.5 },
                    if i & 2 == 0 { -0.5 } else { 0.5 },
                    if i & 4 == 0 { -0.5 } else { 0.5 },
                ))
            })
            .collect();
        let lo = pts.iter().fold(Vec3::splat(f32::MAX), |a, p| a.min(*p));
        let hi = pts.iter().fold(Vec3::splat(f32::MIN), |a, p| a.max(*p));
        (lo, hi)
    }

    #[test]
    fn face_names_map_to_gizmo_faces() {
        assert_eq!(face_index("+X"), Some(0));
        assert_eq!(face_index("-x"), Some(1));
        assert_eq!(face_index("y"), Some(2));
        assert_eq!(face_index(" -z "), Some(5));
        assert_eq!(face_index("up"), None);
    }

    #[test]
    fn resizing_a_face_keeps_the_opposite_face_in_place() {
        let (_d, mut core) = project();
        let mut t = Transform::from_translation(Vec3::new(0.0, 0.25, 0.0));
        t.scale = Vec3::new(4.0, 0.5, 4.0);
        let id = platform(&mut core, t);
        let undo = core.history.undo_len();
        // Lengthen from the -Z side to exactly 6.5 m: +Z stays at 2.
        core.resize_face(id, 5, 6.5).unwrap();
        assert_eq!(core.history.undo_len(), undo + 1, "one undo step");
        let (lo, hi) = world_box(&core, id);
        assert!((hi.z - 2.0).abs() < 1e-4, "{hi}");
        assert!((lo.z - -4.5).abs() < 1e-4, "{lo}");
        // From +X on a turned, parented box.
        let parent = core
            .create_entity(
                "Group",
                None,
                Some(Transform::from_translation(Vec3::X * 3.0)),
            )
            .unwrap();
        let mut t = Transform::from_translation(Vec3::ZERO);
        t.rotation = Quat::from_rotation_y(std::f32::consts::FRAC_PI_2);
        t.scale = Vec3::new(2.0, 1.0, 1.0);
        let turned = platform(&mut core, t);
        core.set_parent(turned, Some(parent)).unwrap();
        let before = world_box(&core, turned);
        core.resize_face(turned, 0, 5.0).unwrap();
        let after = world_box(&core, turned);
        // Local +X points to world -Z: the +Z side (local -X) stays.
        assert!(
            (after.1.z - before.1.z).abs() < 1e-4,
            "{before:?} {after:?}"
        );
        assert!((after.1.z - after.0.z - 5.0).abs() < 1e-4, "{after:?}");
        // Bad input.
        assert!(core.resize_face(id, 6, 1.0).is_err());
        assert!(core.resize_face(id, 0, f32::NAN).is_err());
        assert!(core.resize_face(id, 0, 0.0).is_err());
    }

    #[test]
    fn extruding_a_face_adds_an_attached_block_in_one_step() {
        let (_d, mut core) = project();
        let mut t = Transform::from_translation(Vec3::new(0.0, 0.25, 0.0));
        t.scale = Vec3::new(4.0, 0.5, 4.0);
        let id = platform(&mut core, t);
        let undo = core.history.undo_len();
        let block = core.extrude_face(id, 0, 3.0).unwrap();
        assert_eq!(core.history.undo_len(), undo + 1);
        let (lo, hi) = world_box(&core, block);
        assert!(
            (lo.x - 2.0).abs() < 1e-4 && (hi.x - 5.0).abs() < 1e-4,
            "{lo} {hi}"
        );
        assert!(
            (lo.z - -2.0).abs() < 1e-4 && (hi.y - 0.5).abs() < 1e-4,
            "same section"
        );
        assert!(core.world.has::<MeshRenderer>(block));
        assert_ne!(core.world.name(block), "Platform");
        // Upwards from the top.
        let up = core.extrude_face(id, 2, 1.0).unwrap();
        let (lo, hi) = world_box(&core, up);
        assert!((lo.y - 0.5).abs() < 1e-4 && (hi.y - 1.5).abs() < 1e-4);
        core.undo().unwrap();
        assert!(!core.world.contains(up));
        // Only boxes.
        let empty = core.create_entity("Empty", None, None).unwrap();
        assert!(core.extrude_face(empty, 0, 1.0).is_err());
        assert!(core.extrude_face(id, 0, -1.0).is_err());
        assert!(core.extrude_face(id, 9, 1.0).is_err());
    }
}
