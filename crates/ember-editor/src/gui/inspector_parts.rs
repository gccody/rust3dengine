//! The inspector's "Parts" card: Solid, Visible, Transparency and Colour of
//! an object that draws and collides through its children.
//!
//! A blockout platform's root holds the shape parameters and a rigid body;
//! its "Deck" child holds the mesh and the collider. Without this card the
//! inspector of the object a beginner placed shows no Collider or Mesh
//! Renderer at all, and "make it see-through / walk-through" means finding
//! a hidden child (a Roblox Part has CanCollide and Transparency right on
//! it). The card edits every part at once through
//! [`crate::core::piece_look`]; the edit joins the inspector's undo step.

use egui::{RichText, Ui};

use super::icons;
use super::theme::PALETTE;
use super::widgets::{self, row_with_tip};
use crate::core::EditorCore;
use crate::core::piece_look::PieceLook;
use ember_runtime::core::EntityId;

/// Draws the card for `id` when it acts through parts. Returns the
/// settings the user changed (only the changed ones are `Some`).
pub fn card(u: &mut Ui, core: &EditorCore, id: EntityId) -> Option<PieceLook> {
    let current = PieceLook::read(core.active_world(), id)?;
    let mut out = PieceLook::default();
    egui::Frame::new()
        .fill(PALETTE.bg_raised)
        .corner_radius(4)
        .inner_margin(egui::Margin::same(8))
        .show(u, |u| {
            u.label(
                RichText::new(format!("{}  Parts", icons::STACK))
                    .text_style(super::theme::heading_style()),
            );
            widgets::hint(
                u,
                "This object draws and collides through its parts (its children). \
                 These settings change all of them; scripts can do the same with \
                 `solid`, `visible`, `alpha` and `color` on this object.",
            );
            if let Some(mut solid) = current.solid {
                row_with_tip(
                    u,
                    "Solid",
                    Some(
                        "Things bump into it and can stand on it. Off: the player walks \
                         through it, and it still notices touches (a trigger).",
                    ),
                    |u| {
                        if widgets::checkbox(u, &mut solid).changed() {
                            out.solid = Some(solid);
                        }
                    },
                );
            }
            if let Some(mut visible) = current.visible {
                row_with_tip(
                    u,
                    "Visible",
                    Some("Drawn in the scene and the game. Off: invisible but still there."),
                    |u| {
                        if widgets::checkbox(u, &mut visible).changed() {
                            out.visible = Some(visible);
                        }
                    },
                );
            }
            if let Some(mut t) = current.transparency {
                row_with_tip(
                    u,
                    "Transparency",
                    Some("0 is solid colour, 1 is fully see-through."),
                    |u| {
                        if widgets::drag_f32(u, &mut t, 0.01, 0.0..=1.0).changed() {
                            out.transparency = Some(t.clamp(0.0, 1.0));
                        }
                    },
                );
            }
            if let Some(mut c) = current.color
                && widgets::color3_row(u, "Colour", &mut c)
            {
                out.color = Some(c);
            }
        });
    u.add_space(4.0);
    (out != PieceLook::default()).then_some(out)
}
