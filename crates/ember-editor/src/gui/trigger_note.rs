//! The inspector's note under a trigger collider that players cannot (or can hardly)
//! touch, with the one-click fix for flat pads.
//!
//! The checks live in [`crate::core::trigger_check`]; this draws their verdict where the
//! user is looking when they make the trigger, so "the ball is on the lava and nothing
//! happens" is explained before they press Play.

use egui::{RichText, Ui};
use ember_runtime::core::{EntityId, World};

use super::icons;
use super::theme::PALETTE;
use crate::core::trigger_check::{self, DEFAULT_REACH, TriggerProblem};

/// The label of the fix button (the tutorial names it).
pub const REACH_UP_LABEL: &str = "Make it reach up";

/// What the note shows for `id` (`None`: the trigger is fine, or not a trigger).
pub fn note(world: &World, id: EntityId) -> Option<(TriggerProblem, String)> {
    let p = trigger_check::check_trigger(world, id)?;
    let text = p.message(world);
    Some((p, text))
}

/// Draws the note for the trigger on `id`, if it has one. Returns `true` when the user
/// clicked [`REACH_UP_LABEL`].
pub fn show(u: &mut Ui, world: &World, id: EntityId) -> bool {
    let Some((problem, text)) = note(world, id) else {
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
                        "Stretch the trigger to {DEFAULT_REACH} m above the floor. The mesh keeps \
                         its look: only the invisible trigger grows."
                    ))
                    .clicked();
            }
        });
    clicked
}

#[cfg(test)]
mod tests {
    use super::*;
    use ember_runtime::core::glam::Vec3;
    use ember_runtime::core::{Collider, ColliderShape, Transform};

    #[test]
    fn flat_triggers_get_a_note_and_the_fix_removes_it() {
        let mut w = World::new();
        // The default scene's floor: a 2 cm box, its top at 1 cm.
        let floor = w.spawn_named("Floor");
        w.insert(
            floor,
            Transform {
                scale: Vec3::new(20.0, 1.0, 20.0),
                ..Transform::default()
            },
        )
        .unwrap();
        w.insert(
            floor,
            Collider {
                shape: ColliderShape::Box {
                    half_extents: Vec3::new(0.5, 0.01, 0.5),
                },
                ..Collider::default()
            },
        )
        .unwrap();
        let lava = w.spawn_named("Lava");
        w.insert(
            lava,
            Transform {
                translation: Vec3::new(0.0, 0.05, 0.0),
                scale: Vec3::new(3.0, 0.1, 3.0),
                ..Transform::default()
            },
        )
        .unwrap();
        w.insert(
            lava,
            Collider {
                is_sensor: true,
                ..Collider::default()
            },
        )
        .unwrap();
        let (p, text) = note(&w, lava).unwrap();
        assert!(p.fixable());
        assert!(text.contains("9 cm"), "{text}");
        trigger_check::reach_up(&mut w, lava, DEFAULT_REACH).unwrap();
        assert!(note(&w, lava).is_none());
        // Drawing it does not panic and shows the button.
        let ctx = egui::Context::default();
        w.get_mut::<Transform>(lava).unwrap().scale.y = 0.0;
        let mut out = ctx.run_ui(egui::RawInput::default(), |root| {
            egui::CentralPanel::default().show(root, |u| {
                assert!(!show(u, &w, lava));
            });
        });
        out.textures_delta.clear();
    }
}
