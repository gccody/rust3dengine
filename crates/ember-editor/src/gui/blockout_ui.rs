//! Inspector section of parametric blockout pieces (stairs, ramps, walls
//! with an opening).
//!
//! The fields edit the [`Blockout`] component; the inspector regenerates
//! the piece's parts whenever they change, so dragging "Steps" adds and
//! removes steps live and the whole drag is one undo step. Ranges match
//! the validation in [`crate::core::blockout`], and a wall's opening is
//! fitted back inside the wall after every change
//! ([`crate::core::blockout::fit_opening`]), so a value typed here is
//! always buildable.

use egui::Ui;
use ember_runtime::core::{Blockout, BlockoutShape, EntityId};

use super::widgets::{self, row_with_tip};
use crate::core::blockout::{MAX_STEPS, fit_opening, sanitize};

/// What the user did in the section.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct BlockoutEdit {
    /// A parameter changed (the parts must be regenerated).
    pub changed: bool,
    /// "Rebuild parts" was clicked (regenerate without a change, e.g. after
    /// deleting a step by hand).
    pub rebuild: bool,
}

/// The shape kinds offered in the picker.
const KINDS: [&str; 3] = ["Stairs", "Ramp", "Wall"];

/// The index into [`KINDS`] of a shape.
fn kind_of(shape: &BlockoutShape) -> usize {
    match shape {
        BlockoutShape::Stairs { .. } => 0,
        BlockoutShape::Ramp { .. } => 1,
        BlockoutShape::Wall { .. } => 2,
    }
}

/// Switches a shape to another kind (index into [`KINDS`]) with that
/// kind's defaults, keeping the width (a wall's length).
pub fn switch_kind(shape: BlockoutShape, kind: usize) -> BlockoutShape {
    let width = match shape {
        BlockoutShape::Stairs { width, .. } | BlockoutShape::Ramp { width, .. } => width,
        BlockoutShape::Wall { length, .. } => length,
    };
    if kind == kind_of(&shape) {
        return shape;
    }
    match (kind, shape) {
        (2, _) => match BlockoutShape::DEFAULT_DOOR_WALL {
            BlockoutShape::Wall {
                height,
                thickness,
                opening_width,
                opening_height,
                sill,
                offset,
                ..
            } => fit_opening(BlockoutShape::Wall {
                length: width.max(0.1),
                height,
                thickness,
                opening_width,
                opening_height,
                sill,
                offset,
            }),
            other => other,
        },
        (0, _) => match BlockoutShape::DEFAULT_STAIRS {
            BlockoutShape::Stairs {
                steps, rise, run, ..
            } => BlockoutShape::Stairs {
                steps,
                rise,
                run,
                width,
            },
            other => other,
        },
        _ => match BlockoutShape::DEFAULT_RAMP {
            BlockoutShape::Ramp {
                angle_degrees,
                length,
                thickness,
                ..
            } => BlockoutShape::Ramp {
                angle_degrees,
                length,
                width,
                thickness,
            },
            other => other,
        },
    }
}

/// A one-line summary of the piece's overall size.
pub fn summary(shape: &BlockoutShape) -> String {
    match *shape {
        BlockoutShape::Stairs {
            steps, rise, run, ..
        } => format!(
            "Climbs {:.2} m over {:.2} m",
            rise * steps as f32,
            run * steps as f32
        ),
        BlockoutShape::Ramp {
            angle_degrees,
            length,
            ..
        } => format!(
            "Climbs {:.2} m over {:.2} m",
            length * angle_degrees.to_radians().tan(),
            length
        ),
        BlockoutShape::Wall {
            length,
            height,
            opening_width,
            opening_height,
            sill,
            ..
        } => {
            if opening_width <= 0.0 || opening_height <= 0.0 {
                format!("Solid wall {length:.2} × {height:.2} m")
            } else {
                let what = if sill <= 0.0 { "Door" } else { "Window" };
                format!(
                    "{length:.2} × {height:.2} m wall · {what} {opening_width:.2} × {opening_height:.2} m"
                )
            }
        }
    }
}

/// Draws the section. `id` salts widget ids.
pub fn edit(u: &mut Ui, id: EntityId, b: &mut Blockout) -> BlockoutEdit {
    let mut out = BlockoutEdit::default();
    let mut kind = kind_of(&b.shape);
    if widgets::combo_row(u, "Shape", ("blockout_kind", id.0), &mut kind, &KINDS) {
        b.shape = switch_kind(b.shape, kind);
        out.changed = true;
    }
    let c = &mut out.changed;
    // Field ranges come from a buildable copy, so a damaged value (NaN)
    // never becomes a range bound.
    let safe = sanitize(b.shape);
    match &mut b.shape {
        BlockoutShape::Stairs {
            steps,
            rise,
            run,
            width,
        } => {
            *c |= row_with_tip(u, "Steps", Some("Number of steps."), |u| {
                u.add(egui::DragValue::new(steps).range(1..=MAX_STEPS).speed(0.1))
                    .changed()
            });
            *c |= row_with_tip(
                u,
                "Rise",
                Some("Height of one step (m). A capsule player climbs about 0.3 m."),
                |u| widgets::drag_f32(u, rise, 0.005, 0.01..=10.0).changed(),
            );
            *c |= row_with_tip(u, "Run", Some("Depth of one step (m)."), |u| {
                widgets::drag_f32(u, run, 0.005, 0.01..=10.0).changed()
            });
            *c |= row_with_tip(u, "Width", Some("Width of the flight (m)."), |u| {
                widgets::drag_f32(u, width, 0.05, 0.01..=1000.0).changed()
            });
        }
        BlockoutShape::Ramp {
            angle_degrees,
            length,
            width,
            thickness,
        } => {
            *c |= row_with_tip(u, "Angle", Some("Slope in degrees."), |u| {
                u.add(
                    egui::DragValue::new(angle_degrees)
                        .range(1.0..=80.0)
                        .speed(0.2)
                        .suffix("°"),
                )
                .changed()
            });
            *c |= row_with_tip(u, "Length", Some("Horizontal length (m)."), |u| {
                widgets::drag_f32(u, length, 0.05, 0.05..=1000.0).changed()
            });
            *c |= row_with_tip(u, "Width", Some("Width (m)."), |u| {
                widgets::drag_f32(u, width, 0.05, 0.01..=1000.0).changed()
            });
            *c |= row_with_tip(u, "Thickness", Some("Slab thickness (m)."), |u| {
                widgets::drag_f32(u, thickness, 0.01, 0.01..=10.0).changed()
            });
        }
        BlockoutShape::Wall {
            length,
            height,
            thickness,
            opening_width,
            opening_height,
            sill,
            offset,
        } => {
            let mut w = false;
            w |= row_with_tip(u, "Length", Some("Length of the wall (m)."), |u| {
                widgets::drag_f32(u, length, 0.05, 0.1..=1000.0).changed()
            });
            w |= row_with_tip(u, "Height", Some("Height of the wall (m)."), |u| {
                widgets::drag_f32(u, height, 0.05, 0.1..=100.0).changed()
            });
            w |= row_with_tip(u, "Thickness", Some("Thickness of the wall (m)."), |u| {
                widgets::drag_f32(u, thickness, 0.01, 0.01..=10.0).changed()
            });
            let (l, h) = match safe {
                BlockoutShape::Wall { length, height, .. } => (length, height),
                _ => (4.0, 3.0),
            };
            w |= row_with_tip(
                u,
                "Opening width",
                Some("Width of the door or window (m). 0 makes a solid wall."),
                |u| widgets::drag_f32(u, opening_width, 0.05, 0.0..=l).changed(),
            );
            w |= row_with_tip(
                u,
                "Opening height",
                Some("Height of the door or window (m). A capsule player needs about 2 m."),
                |u| widgets::drag_f32(u, opening_height, 0.05, 0.0..=h).changed(),
            );
            let top = if opening_height.is_finite() {
                (h - *opening_height).max(0.0)
            } else {
                h
            };
            w |= row_with_tip(
                u,
                "Sill height",
                Some("Height of the opening's bottom edge (m): 0 for a door."),
                |u| widgets::drag_f32(u, sill, 0.05, 0.0..=top).changed(),
            );
            w |= row_with_tip(
                u,
                "Opening offset",
                Some("Moves the opening along the wall from its centre (m)."),
                |u| widgets::drag_f32(u, offset, 0.05, -l * 0.5..=l * 0.5).changed(),
            );
            *c |= w;
        }
    }
    if out.changed {
        b.shape = fit_opening(b.shape);
    }
    widgets::hint(u, &summary(&b.shape));
    if u.small_button("Rebuild parts")
        .on_hover_text("Regenerate the generated parts (children tagged blockout_part).")
        .clicked()
    {
        out.rebuild = true;
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn switching_kind_uses_defaults_and_keeps_width() {
        let stairs = BlockoutShape::Stairs {
            steps: 3,
            rise: 0.2,
            run: 0.4,
            width: 5.0,
        };
        assert_eq!(switch_kind(stairs, 0), stairs, "same kind: unchanged");
        match switch_kind(stairs, 1) {
            BlockoutShape::Ramp { width, length, .. } => {
                assert_eq!(width, 5.0);
                assert_eq!(length, 4.0);
            }
            other => panic!("{other:?}"),
        }
        let back = switch_kind(switch_kind(stairs, 1), 0);
        assert!(matches!(back, BlockoutShape::Stairs { steps: 8, width, .. } if width == 5.0));
        let wall = switch_kind(stairs, 2);
        assert!(
            matches!(wall, BlockoutShape::Wall { length, opening_width, .. } if length == 5.0 && opening_width == 1.2),
            "{wall:?}"
        );
        assert!(
            matches!(switch_kind(wall, 0), BlockoutShape::Stairs { width, .. } if width == 5.0)
        );
        // A narrow piece becomes a wall whose door still fits.
        let narrow = switch_kind(
            BlockoutShape::Stairs {
                steps: 3,
                rise: 0.2,
                run: 0.4,
                width: 0.5,
            },
            2,
        );
        assert!(
            crate::core::blockout::validate(&narrow).is_ok(),
            "{narrow:?}"
        );
    }

    #[test]
    fn summary_reports_climb() {
        assert_eq!(
            summary(&BlockoutShape::DEFAULT_STAIRS),
            "Climbs 1.20 m over 2.40 m"
        );
        assert_eq!(
            summary(&BlockoutShape::DEFAULT_RAMP),
            "Climbs 1.00 m over 4.00 m"
        );
        assert_eq!(
            summary(&BlockoutShape::DEFAULT_DOOR_WALL),
            "4.00 × 3.00 m wall · Door 1.20 × 2.10 m"
        );
        assert!(summary(&BlockoutShape::DEFAULT_WINDOW_WALL).contains("Window"));
    }
}
