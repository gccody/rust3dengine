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
use ember_runtime::core::{Collider, ColliderShape, EntityId, World};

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

/// The world-space size of the box collider on `id` when the entity is scaled (its
/// sizes in the inspector are in the entity's own units), e.g. "In the world: 3.00 ×
/// 0.26 × 3.00 m (the entity is scaled 3 × 0.01 × 3)". `None` for other shapes, unscaled
/// entities and non-finite transforms.
pub fn world_size_note(world: &World, id: EntityId) -> Option<String> {
    let col = world.get::<Collider>(id).map(|c| *c)?;
    let ColliderShape::Box { half_extents } = col.shape else {
        return None;
    };
    let (scale, _, _) = world
        .live_global_transform(id)
        .matrix()
        .to_scale_rotation_translation();
    if !scale.is_finite() || (scale - Vec3::ONE).abs().max_element() < 1e-3 {
        return None;
    }
    let size = half_extents * 2.0 * scale.abs();
    let g = |v: f32| {
        let s = format!("{v:.3}");
        s.trim_end_matches('0').trim_end_matches('.').to_string()
    };
    Some(format!(
        "In the world: {:.2} × {:.2} × {:.2} m (sizes above are in the entity's own units; it \
         is scaled {} × {} × {})",
        size.x,
        size.y,
        size.z,
        g(scale.x),
        g(scale.y),
        g(scale.z)
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use ember_runtime::core::{BodyType, RigidBody, Transform};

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
        // Its height now reads 26 units: the size note gives metres.
        let size = world_size_note(&core.world, lava).unwrap();
        assert!(
            size.starts_with("In the world: 3.00 × 0.26 × 3.00 m"),
            "{size}"
        );
        assert!(size.contains("scaled 3 × 0.01 × 3"), "{size}");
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
    fn unscaled_or_round_colliders_get_no_size_note() {
        let mut w = World::new();
        let id = w.spawn_named("Box");
        w.insert(id, Transform::default()).unwrap();
        w.insert(id, Collider::default()).unwrap();
        assert_eq!(world_size_note(&w, id), None);
        w.get_mut::<Transform>(id).unwrap().scale = Vec3::splat(2.0);
        assert!(world_size_note(&w, id).is_some());
        w.get_mut::<Collider>(id).unwrap().shape = ColliderShape::Sphere { radius: 0.5 };
        assert_eq!(world_size_note(&w, id), None);
    }
}
