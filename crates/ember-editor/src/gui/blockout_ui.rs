//! Inspector section of parametric blockout pieces (stairs, ramps, walls
//! with or without an opening).
//!
//! The fields edit the [`Blockout`] component; the inspector regenerates
//! the piece's parts whenever they change, so dragging "Steps" adds and
//! removes steps live and the whole drag is one undo step. Stairs and
//! ramps are sized by how high they climb over how far, the way a level
//! designer measures them (the angle and the step size are shown, and the
//! angle can be typed too); every wall, plain or with a door or window,
//! is the same kind of piece with the same fields. Ranges match the
//! validation in [`crate::core::blockout`], and a wall's opening is fitted
//! back inside the wall after every change
//! ([`crate::core::blockout::fit_opening`]), so a value typed here is
//! always buildable.

use egui::Ui;
use ember_runtime::core::glam::Vec3;
use ember_runtime::core::{Blockout, BlockoutPivot, BlockoutShape, EntityId};

use super::widgets::{self, row_with_tip};
use crate::core::blockout::{MAX_RAMP_DEGREES, MAX_STEPS, fit_opening, pivot_shift, sanitize};

/// What the user did in the section.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct BlockoutEdit {
    /// A parameter changed (the parts must be regenerated).
    pub changed: bool,
    /// "Rebuild parts" was clicked (regenerate without a change, e.g. after
    /// deleting a step by hand).
    pub rebuild: bool,
    /// The pivot changed: the piece's local translation must move by this
    /// (in its own unrotated, unscaled space; see
    /// [`crate::core::blockout::pivot_shift`]) so its geometry stays put.
    pub shift: Vec3,
}

/// The shape kinds offered in the picker.
const KINDS: [&str; 5] = ["Stairs", "Ramp", "Wall", "Platform", "Pillar"];

/// The cross-sections a pillar can have.
const SECTIONS: [&str; 2] = ["Square", "Round"];

/// The openings a wall can have.
const OPENINGS: [&str; 3] = ["None (solid)", "Door", "Window"];

/// The index into [`KINDS`] of a shape.
fn kind_of(shape: &BlockoutShape) -> usize {
    match shape {
        BlockoutShape::Stairs { .. } => 0,
        BlockoutShape::Ramp { .. } => 1,
        BlockoutShape::Wall { .. } => 2,
        BlockoutShape::Platform { .. } => 3,
        BlockoutShape::Pillar { .. } => 4,
    }
}

/// The index into [`OPENINGS`] of a wall's opening (0 for other shapes).
pub fn opening_of(shape: &BlockoutShape) -> usize {
    match *shape {
        BlockoutShape::Wall {
            opening_width,
            opening_height,
            sill,
            ..
        } if opening_width > 0.0 && opening_height > 0.0 => {
            if sill > 0.0 {
                2
            } else {
                1
            }
        }
        _ => 0,
    }
}

/// A wall given another kind of opening (index into [`OPENINGS`]) with
/// that kind's default size, keeping its length, height and thickness.
pub fn set_opening(shape: BlockoutShape, opening: usize) -> BlockoutShape {
    let BlockoutShape::Wall {
        length,
        height,
        thickness,
        ..
    } = shape
    else {
        return shape;
    };
    let template = match opening {
        1 => BlockoutShape::DEFAULT_DOOR_WALL,
        2 => BlockoutShape::DEFAULT_WINDOW_WALL,
        _ => BlockoutShape::DEFAULT_WALL,
    };
    match template {
        BlockoutShape::Wall {
            opening_width,
            opening_height,
            sill,
            offset,
            ..
        } => fit_opening(BlockoutShape::Wall {
            length,
            height,
            thickness,
            opening_width,
            opening_height,
            sill,
            offset,
        }),
        other => other,
    }
}

/// Switches a shape to another kind (index into [`KINDS`]) with that
/// kind's defaults, keeping the width (a wall's length); stairs and ramps
/// swap into each other keeping their height and length too (the same
/// climb).
pub fn switch_kind(shape: BlockoutShape, kind: usize) -> BlockoutShape {
    if kind == kind_of(&shape) {
        return shape;
    }
    let (width, climb) = match shape {
        BlockoutShape::Stairs {
            width,
            height,
            length,
            ..
        }
        | BlockoutShape::Ramp {
            width,
            height,
            length,
        } => (width, Some((height, length))),
        BlockoutShape::Wall { length, .. } => (length, None),
        BlockoutShape::Platform { width, .. } | BlockoutShape::Pillar { width, .. } => {
            (width, None)
        }
    };
    let out = match kind {
        4 => match BlockoutShape::DEFAULT_PILLAR {
            BlockoutShape::Pillar { height, round, .. } => {
                // As wide as the piece was, up to a sturdy column.
                let side = width.min(2.0);
                BlockoutShape::Pillar {
                    width: side,
                    depth: side,
                    height,
                    round,
                }
            }
            other => other,
        },
        3 => BlockoutShape::Platform {
            width,
            depth: climb.map_or(4.0, |(_, l)| l),
            height: 0.5,
        },
        2 => match BlockoutShape::DEFAULT_DOOR_WALL {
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
        0 => {
            let (height, length) = climb.unwrap_or((1.2, 2.4));
            BlockoutShape::Stairs {
                height,
                length,
                width,
                steps: 0,
            }
        }
        _ => {
            let (height, length) = climb.unwrap_or((1.0, 4.0));
            BlockoutShape::Ramp {
                height,
                length,
                width,
            }
        }
    };
    sanitize(out)
}

/// A one-line summary of the piece's overall size.
pub fn summary(shape: &BlockoutShape) -> String {
    match *shape {
        BlockoutShape::Stairs { height, length, .. } => format!(
            "Climbs {height:.2} m over {length:.2} m · {} steps of {:.3} m",
            shape.step_count(),
            shape.step_rise()
        ),
        BlockoutShape::Ramp { height, length, .. } => format!(
            "Climbs {height:.2} m over {length:.2} m · {:.1}°",
            slope_degrees(height, length)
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
        BlockoutShape::Platform {
            width,
            depth,
            height,
        } => format!("Platform {width:.2} × {depth:.2} m, {height:.2} m thick"),
        BlockoutShape::Pillar {
            width,
            depth,
            height,
            round,
        } => {
            if round && (width - depth).abs() < 1e-4 {
                format!("Round pillar Ø {width:.2} m, {height:.2} m tall")
            } else if round {
                format!("Oval pillar {width:.2} × {depth:.2} m, {height:.2} m tall")
            } else {
                format!("Pillar {width:.2} × {depth:.2} m, {height:.2} m tall")
            }
        }
    }
}

/// The slope of a climb of `height` over `length`, in degrees.
pub fn slope_degrees(height: f32, length: f32) -> f32 {
    if length > 0.0 {
        (height / length).atan().to_degrees()
    } else {
        90.0
    }
}

/// Draws the section. `id` salts widget ids.
pub fn edit(u: &mut Ui, id: EntityId, b: &mut Blockout) -> BlockoutEdit {
    let mut out = BlockoutEdit::default();
    let before = *b;
    let mut kind = kind_of(&b.shape);
    if widgets::combo_row(u, "Shape", ("blockout_kind", id.0), &mut kind, &KINDS) {
        b.shape = switch_kind(b.shape, kind);
        out.changed = true;
    }
    if b.shape.climbs() {
        let mut pivot = BlockoutPivot::ALL
            .iter()
            .position(|p| *p == b.pivot)
            .unwrap_or(0);
        let labels: Vec<&str> = BlockoutPivot::ALL.iter().map(|p| p.label()).collect();
        if widgets::combo_row(u, "Pivot", ("blockout_pivot", id.0), &mut pivot, &labels) {
            b.pivot = BlockoutPivot::ALL[pivot];
            out.changed = true;
        }
    }
    let c = &mut out.changed;
    // Field ranges come from a buildable copy, so a damaged value (NaN)
    // never becomes a range bound.
    let safe = sanitize(b.shape);
    match &mut b.shape {
        BlockoutShape::Stairs {
            height,
            length,
            width,
            steps,
        } => {
            *c |= row_with_tip(
                u,
                "Height",
                Some("How high the flight climbs (m): the top of the last step."),
                |u| widgets::drag_f32(u, height, 0.05, 0.01..=100.0).changed(),
            );
            *c |= row_with_tip(
                u,
                "Length",
                Some("How far the flight runs (m), from the first step to the top."),
                |u| widgets::drag_f32(u, length, 0.05, 0.01..=1000.0).changed(),
            );
            *c |= row_with_tip(u, "Width", Some("Width of the flight (m)."), |u| {
                widgets::drag_f32(u, width, 0.05, 0.01..=1000.0).changed()
            });
            let derived = safe.step_count();
            *c |= row_with_tip(
                u,
                "Steps",
                Some(
                    "Number of steps. Auto picks the count that makes each step about 15 cm high \
                     (a capsule player climbs up to about 30 cm).",
                ),
                |u| {
                    let mut auto = *steps == 0;
                    let mut changed = false;
                    u.horizontal(|u| {
                        let mut n = if auto { derived } else { *steps };
                        if u.add_enabled(
                            !auto,
                            egui::DragValue::new(&mut n).range(1..=MAX_STEPS).speed(0.1),
                        )
                        .changed()
                        {
                            *steps = n;
                            changed = true;
                        }
                        if u.checkbox(&mut auto, "Auto").changed() {
                            *steps = if auto { 0 } else { derived };
                            changed = true;
                        }
                    });
                    changed
                },
            );
            widgets::hint(
                u,
                &format!(
                    "Each step {:.3} m high × {:.3} m deep · {:.1}°",
                    safe.step_rise(),
                    safe.step_run(),
                    match safe {
                        BlockoutShape::Stairs { height, length, .. } =>
                            slope_degrees(height, length),
                        _ => 0.0,
                    }
                ),
            );
        }
        BlockoutShape::Ramp {
            height,
            length,
            width,
        } => {
            *c |= row_with_tip(
                u,
                "Height",
                Some("How high the ramp climbs (m), at its high end."),
                |u| widgets::drag_f32(u, height, 0.05, 0.01..=100.0).changed(),
            );
            *c |= row_with_tip(
                u,
                "Length",
                Some("How far the ramp runs (m), measured flat."),
                |u| widgets::drag_f32(u, length, 0.05, 0.05..=1000.0).changed(),
            );
            *c |= row_with_tip(u, "Width", Some("Width (m)."), |u| {
                widgets::drag_f32(u, width, 0.05, 0.01..=1000.0).changed()
            });
            let (h, l) = match safe {
                BlockoutShape::Ramp { height, length, .. } => (height, length),
                _ => (1.0, 4.0),
            };
            let mut angle = slope_degrees(h, l);
            if row_with_tip(
                u,
                "Angle",
                Some(
                    "The slope this height and length make (degrees). Typing an angle changes the \
                     height and keeps the length. Character controllers climb up to 45° by default.",
                ),
                |u| {
                    u.add(
                        egui::DragValue::new(&mut angle)
                            .range(0.5..=MAX_RAMP_DEGREES)
                            .speed(0.2)
                            .max_decimals(2)
                            .suffix("°"),
                    )
                    .changed()
                },
            ) {
                *height = (l * angle.to_radians().tan()).clamp(0.01, 100.0);
                *c = true;
            }
        }
        BlockoutShape::Wall {
            length,
            height,
            thickness,
            ..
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
            *c |= w;
        }
        BlockoutShape::Platform {
            width,
            depth,
            height,
        } => {
            *c |= row_with_tip(
                u,
                "Width",
                Some("Size along the piece's X axis (m)."),
                |u| widgets::drag_f32(u, width, 0.05, 0.01..=1000.0).changed(),
            );
            *c |= row_with_tip(
                u,
                "Depth",
                Some("Size along the piece's Z axis (m)."),
                |u| widgets::drag_f32(u, depth, 0.05, 0.01..=1000.0).changed(),
            );
            *c |= row_with_tip(
                u,
                "Height",
                Some("Thickness (m); the platform stands on its origin, its top this high."),
                |u| widgets::drag_f32(u, height, 0.05, 0.01..=100.0).changed(),
            );
        }
        BlockoutShape::Pillar {
            width,
            depth,
            height,
            round,
        } => {
            let mut section = usize::from(*round);
            if widgets::combo_row(
                u,
                "Section",
                ("blockout_section", id.0),
                &mut section,
                &SECTIONS,
            ) {
                *round = section == 1;
                *c = true;
            }
            *c |= row_with_tip(
                u,
                "Width",
                Some("Size along the piece's X axis (m); a round pillar's diameter."),
                |u| widgets::drag_f32(u, width, 0.05, 0.01..=100.0).changed(),
            );
            *c |= row_with_tip(
                u,
                "Depth",
                Some("Size along the piece's Z axis (m); equal to the width for a circle."),
                |u| widgets::drag_f32(u, depth, 0.05, 0.01..=100.0).changed(),
            );
            *c |= row_with_tip(
                u,
                "Height",
                Some("Height (m); the pillar stands on its origin."),
                |u| widgets::drag_f32(u, height, 0.05, 0.01..=1000.0).changed(),
            );
        }
    }
    if matches!(b.shape, BlockoutShape::Wall { .. }) {
        let mut opening = opening_of(&b.shape);
        if widgets::combo_row(
            u,
            "Opening",
            ("blockout_opening", id.0),
            &mut opening,
            &OPENINGS,
        ) {
            b.shape = set_opening(b.shape, opening);
            out.changed = true;
        }
        if opening > 0 {
            out.changed |= opening_fields(u, &mut b.shape, safe);
        }
    }
    if out.changed {
        b.shape = fit_opening(b.shape);
    }
    if b.pivot != before.pivot {
        out.shift = pivot_shift(&before, b);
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

/// The opening's fields of a wall with an opening. Returns whether one
/// changed.
fn opening_fields(u: &mut Ui, shape: &mut BlockoutShape, safe: BlockoutShape) -> bool {
    let BlockoutShape::Wall {
        opening_width,
        opening_height,
        sill,
        offset,
        ..
    } = shape
    else {
        return false;
    };
    let (l, h) = match safe {
        BlockoutShape::Wall { length, height, .. } => (length, height),
        _ => (4.0, 3.0),
    };
    let mut w = false;
    w |= row_with_tip(
        u,
        "Opening width",
        Some("Width of the door or window (m)."),
        |u| widgets::drag_f32(u, opening_width, 0.05, 0.0..=l).changed(),
    );
    w |= row_with_tip(
        u,
        "Opening height",
        Some(
            "Height of the door or window (m). A standard 1.8 m character needs about 2.1 m, \
             a 2 m capsule about 2.3 m.",
        ),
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
    w
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn switching_kind_uses_defaults_and_keeps_width() {
        let stairs = BlockoutShape::Stairs {
            height: 0.6,
            length: 1.2,
            width: 5.0,
            steps: 3,
        };
        assert_eq!(switch_kind(stairs, 0), stairs, "same kind: unchanged");
        match switch_kind(stairs, 1) {
            BlockoutShape::Ramp {
                width,
                length,
                height,
            } => {
                assert_eq!((width, length, height), (5.0, 1.2, 0.6), "the same climb");
            }
            other => panic!("{other:?}"),
        }
        let back = switch_kind(switch_kind(stairs, 1), 0);
        assert!(
            matches!(back, BlockoutShape::Stairs { steps: 0, width, height, .. } if width == 5.0 && height == 0.6)
        );
        let wall = switch_kind(stairs, 2);
        assert!(
            matches!(wall, BlockoutShape::Wall { length, opening_width, .. } if length == 5.0 && opening_width == 1.2),
            "{wall:?}"
        );
        assert!(matches!(
            switch_kind(wall, 0),
            BlockoutShape::Stairs { width, .. } if width == 5.0
        ));
        // A narrow piece becomes a wall whose door still fits.
        let narrow = switch_kind(
            BlockoutShape::Stairs {
                height: 0.6,
                length: 1.2,
                width: 0.5,
                steps: 0,
            },
            2,
        );
        assert!(
            crate::core::blockout::validate(&narrow).is_ok(),
            "{narrow:?}"
        );
    }

    #[test]
    fn walls_switch_between_solid_door_and_window() {
        let solid = BlockoutShape::DEFAULT_WALL;
        assert_eq!(opening_of(&solid), 0);
        let door = set_opening(solid, 1);
        assert_eq!(opening_of(&door), 1);
        let window = set_opening(door, 2);
        assert_eq!(opening_of(&window), 2);
        assert_eq!(set_opening(window, 0), solid);
        // The wall's own size is kept.
        let long = BlockoutShape::Wall {
            length: 9.0,
            height: 4.0,
            thickness: 0.5,
            opening_width: 0.0,
            opening_height: 0.0,
            sill: 0.0,
            offset: 0.0,
        };
        assert!(matches!(
            set_opening(long, 1),
            BlockoutShape::Wall {
                length: 9.0,
                height: 4.0,
                thickness: 0.5,
                ..
            }
        ));
        assert_eq!(
            set_opening(BlockoutShape::DEFAULT_RAMP, 1),
            BlockoutShape::DEFAULT_RAMP
        );
    }

    #[test]
    fn summary_reports_climb() {
        assert_eq!(
            summary(&BlockoutShape::DEFAULT_STAIRS),
            "Climbs 1.20 m over 2.40 m · 8 steps of 0.150 m"
        );
        assert_eq!(
            summary(&BlockoutShape::DEFAULT_RAMP),
            "Climbs 1.00 m over 4.00 m · 14.0°"
        );
        assert_eq!(
            summary(&BlockoutShape::DEFAULT_DOOR_WALL),
            "4.00 × 3.00 m wall · Door 1.20 × 2.30 m"
        );
        assert_eq!(
            summary(&BlockoutShape::DEFAULT_WALL),
            "Solid wall 4.00 × 3.00 m"
        );
        assert!(summary(&BlockoutShape::DEFAULT_WINDOW_WALL).contains("Window"));
        assert!((slope_degrees(2.0, 4.0) - 26.565).abs() < 1e-3);
    }
}
