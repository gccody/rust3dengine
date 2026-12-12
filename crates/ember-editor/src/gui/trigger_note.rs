//! The inspector's notes under a collider: a trigger that can never fire (in red, with
//! the one-click fix when there is one), and the collider's size in metres when the
//! entity is scaled; and under the rigid body (or the collider of a body-less entity), a
//! script that moves a Static object, with the one-click fix
//! ([`crate::core::static_movers`]).
//!
//! The checks live in [`crate::core::trigger_check`]; this draws their verdict where the
//! user is looking when they make the trigger, so "the ball is on the lava and nothing
//! happens" is explained before they press Play. The size note answers the other
//! surprise of scaled entities: a collider's sizes are in the entity's own units, so a
//! 1 m tall trigger on a slab scaled to 0.1 shows a height of 10.

use egui::{RichText, Ui};
use ember_runtime::core::glam::Vec3;
use ember_runtime::core::{ColliderShape, EntityId, World};

use super::icons;
use super::theme::PALETTE;
use crate::core::EditorCore;
use crate::core::static_movers::MAKE_KINEMATIC_LABEL;
use crate::core::trigger_check::{DEFAULT_REACH, TriggerProblem};

/// The label of the fix button.
pub const REACH_UP_LABEL: &str = "Make it reach up";

/// What the note shows for `id` (`None`: the trigger is fine, or not a trigger).
pub fn note(core: &EditorCore, id: EntityId) -> Option<(TriggerProblem, String)> {
    let p = core.trigger_problem(id)?;
    let text = p.message(core.active_world());
    Some((p, text))
}

/// Draws the note for the trigger on `id`, if it has one. Returns `true` when the user
/// clicked [`REACH_UP_LABEL`].
pub fn show(u: &mut Ui, core: &EditorCore, id: EntityId) -> bool {
    let Some((problem, text)) = note(core, id) else {
        return false;
    };
    let color = if problem.never_fires() {
        PALETTE.error
    } else {
        PALETTE.warning
    };
    let mut clicked = false;
    u.add_space(2.0);
    egui::Frame::new()
        .fill(PALETTE.accent_bg)
        .corner_radius(4)
        .inner_margin(6)
        .show(u, |u| {
            u.add(
                egui::Label::new(
                    RichText::new(format!("{}  {text}", icons::WARNING))
                        .small()
                        .color(color),
                )
                .wrap(),
            );
            if problem.fixable() {
                clicked = u
                    .small_button(REACH_UP_LABEL)
                    .on_hover_text(format!(
                        "Stretch the trigger to {:.0} cm above the floor. The mesh keeps its \
                         look: only the invisible trigger grows.",
                        DEFAULT_REACH * 100.0
                    ))
                    .clicked();
            }
        });
    clicked
}

/// Draws the note of a script moving the Static object `id`, if there is one. Returns
/// `true` when the user clicked [`MAKE_KINEMATIC_LABEL`].
pub fn show_static_mover(u: &mut Ui, core: &EditorCore, id: EntityId) -> bool {
    let Some(problem) = core.static_mover(id) else {
        return false;
    };
    let mut clicked = false;
    u.add_space(2.0);
    egui::Frame::new()
        .fill(PALETTE.accent_bg)
        .corner_radius(4)
        .inner_margin(6)
        .show(u, |u| {
            u.add(
                egui::Label::new(
                    RichText::new(format!("{}  {}", icons::WARNING, problem.message()))
                        .small()
                        .color(PALETTE.warning),
                )
                .wrap(),
            );
            clicked = u
                .small_button(MAKE_KINEMATIC_LABEL)
                .on_hover_text(
                    "Set the Rigid Body type to Kinematic: moved by its script, it slides \
                     smoothly, carries what stands on it and pushes the player. Undo restores it.",
                )
                .clicked();
        });
    clicked
}

/// The entity's world scale (absolute) when it is scaled at all: what the
/// physics multiplies its collider's sizes by. `None` for unscaled entities
/// and non-finite transforms.
pub fn world_scale(world: &World, id: EntityId) -> Option<Vec3> {
    let (scale, _, _) = world
        .live_global_transform(id)
        .matrix()
        .to_scale_rotation_translation();
    let scale = scale.abs();
    (scale.is_finite()
        && scale.min_element() > 1e-6
        && (scale - Vec3::ONE).abs().max_element() >= 1e-3)
        .then_some(scale)
}

/// A collider shape's sizes in the world for an entity scaled `scale`, or
/// back (`to_world` false), the way the physics scales primitives: a box
/// per axis, a sphere's radius by the largest scale, a capsule's or
/// cylinder's height by Y and radius by the larger horizontal scale.
pub fn scaled_collider(shape: ColliderShape, scale: Vec3, to_world: bool) -> ColliderShape {
    let s = scale.abs().max(Vec3::splat(1e-6));
    let by = |v: f32, k: f32| if to_world { v * k } else { v / k };
    let radial = s.x.max(s.z);
    match shape {
        ColliderShape::Box { half_extents } => ColliderShape::Box {
            half_extents: if to_world {
                half_extents * s
            } else {
                half_extents / s
            },
        },
        ColliderShape::Sphere { radius } => ColliderShape::Sphere {
            radius: by(radius, s.max_element()),
        },
        ColliderShape::Capsule {
            half_height,
            radius,
        } => ColliderShape::Capsule {
            half_height: by(half_height, s.y),
            radius: by(radius, radial),
        },
        ColliderShape::Cylinder {
            half_height,
            radius,
        } => ColliderShape::Cylinder {
            half_height: by(half_height, s.y),
            radius: by(radius, radial),
        },
        #[allow(unreachable_patterns)]
        other => other,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ember_runtime::core::{BodyType, Collider, RigidBody, Transform};

    #[test]
    fn flush_triggers_get_a_red_note_and_the_fix_removes_it() {
        let dir = tempfile::tempdir().unwrap();
        let mut core = EditorCore::open(dir.path(), true).unwrap();
        // The default scene's floor: a 2 cm box, its top at 1 cm. A lava slab level with it.
        let lava = core
            .edit("Lava", |w, _| {
                let lava = w.spawn_named("Lava");
                w.insert(
                    lava,
                    Transform {
                        translation: Vec3::new(4.0, 0.005, 0.0),
                        scale: Vec3::new(3.0, 0.01, 3.0),
                        ..Transform::default()
                    },
                )
                .map_err(|e| crate::core::EditorError::Invalid(e.to_string()))?;
                w.insert(
                    lava,
                    Collider {
                        is_sensor: true,
                        ..Collider::default()
                    },
                )
                .map_err(|e| crate::core::EditorError::Invalid(e.to_string()))?;
                Ok(lava)
            })
            .unwrap();
        let floor = core.world.find_by_name("Floor").unwrap();
        assert!(
            core.world
                .get::<RigidBody>(floor)
                .is_none_or(|b| b.body_type == BodyType::Fixed)
        );
        let (p, text) = note(&core, lava).unwrap();
        assert!(p.fixable() && p.never_fires());
        assert!(text.contains("level with the top of `Floor`"), "{text}");
        assert!(core.trigger_reach_up(lava, DEFAULT_REACH).unwrap());
        assert!(note(&core, lava).is_none());
        // Its height now reads 26 units: the World row gives metres.
        let scale = world_scale(&core.world, lava).unwrap();
        let shape = core.world.get::<Collider>(lava).unwrap().shape;
        let ColliderShape::Box { half_extents } = scaled_collider(shape, scale, true) else {
            panic!("{shape:?}")
        };
        assert!(
            (half_extents * 2.0).abs_diff_eq(Vec3::new(3.0, 0.26, 3.0), 0.005),
            "{half_extents}"
        );
        assert!(
            scale.abs_diff_eq(Vec3::new(3.0, 0.01, 3.0), 1e-5),
            "{scale}"
        );
        // Drawing it does not panic.
        let ctx = egui::Context::default();
        core.undo().unwrap();
        let mut out = ctx.run_ui(egui::RawInput::default(), |root| {
            egui::CentralPanel::default().show(root, |u| {
                assert!(!show(u, &core, lava));
            });
        });
        out.textures_delta.clear();
    }

    #[test]
    fn collider_sizes_convert_to_the_world_and_back() {
        let scale = Vec3::new(2.0, 0.1, 4.0);
        let b = ColliderShape::Box {
            half_extents: Vec3::new(0.5, 2.5, 0.5),
        };
        let ColliderShape::Box { half_extents } = scaled_collider(b, scale, true) else {
            panic!()
        };
        // 5 local units tall on a plate scaled 0.1 is 0.5 m.
        assert!(half_extents.abs_diff_eq(Vec3::new(1.0, 0.25, 2.0), 1e-6));
        let back = scaled_collider(scaled_collider(b, scale, true), scale, false);
        let ColliderShape::Box { half_extents } = back else {
            panic!()
        };
        assert!(half_extents.abs_diff_eq(Vec3::new(0.5, 2.5, 0.5), 1e-5));
        let ColliderShape::Sphere { radius } =
            scaled_collider(ColliderShape::Sphere { radius: 0.5 }, scale, true)
        else {
            panic!()
        };
        assert!((radius - 2.0).abs() < 1e-6, "the largest scale");
        let ColliderShape::Capsule {
            half_height,
            radius,
        } = scaled_collider(
            ColliderShape::Capsule {
                half_height: 1.0,
                radius: 0.5,
            },
            scale,
            true,
        )
        else {
            panic!()
        };
        assert!((half_height - 0.1).abs() < 1e-6 && (radius - 2.0).abs() < 1e-6);
        // Unscaled and degenerate transforms have no world scale.
        let mut w = World::new();
        let id = w.spawn();
        w.insert(id, Transform::default()).unwrap();
        w.update_global_transforms();
        assert_eq!(world_scale(&w, id), None);
        w.insert(
            id,
            Transform {
                scale: Vec3::new(1.0, -0.1, 1.0),
                ..Default::default()
            },
        )
        .unwrap();
        w.update_global_transforms();
        assert!(
            world_scale(&w, id)
                .unwrap()
                .abs_diff_eq(Vec3::new(1.0, 0.1, 1.0), 1e-5)
        );
    }
}
