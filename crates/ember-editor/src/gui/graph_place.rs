//! Where a new node goes in a node editor (material graphs, animation
//! graphs): at the pointer, or at the nearest free spot next to it.
//!
//! Nodes added from the toolbar's "Add node" button, or several in a row
//! at the same pointer position, used to land exactly on top of each other
//! (a technical artist built a graph with every new node hidden under the
//! last one). Unreal and Blender put a new node where you asked unless that
//! covers another one; then it moves to the closest spot that is free.

use egui::{Rect, Vec2, pos2};

/// Space kept between a new node and the nodes around it (graph units).
pub const GAP: f32 = 16.0;

/// The top-left corner for a node of `size` wanted at `at` that overlaps
/// none of `occupied` (with [`GAP`] around each): `at` itself when it is
/// free, otherwise the free spot nearest to it, searched below, to the
/// right, above and to the left in growing rings of half a node.
#[must_use]
pub fn free_spot(at: egui::Vec2, size: Vec2, occupied: &[Rect]) -> egui::Vec2 {
    let fits = |p: egui::Vec2| {
        let r = Rect::from_min_size(pos2(p.x, p.y), size).expand(GAP * 0.5);
        occupied.iter().all(|o| !o.expand(GAP * 0.5).intersects(r))
    };
    if fits(at) {
        return at;
    }
    let step = egui::vec2((size.x + GAP) * 0.5, (size.y + GAP) * 0.5);
    let mut best: Option<(f32, egui::Vec2)> = None;
    for ring in 1..=24i32 {
        for dx in -ring..=ring {
            for dy in -ring..=ring {
                if dx.abs() != ring && dy.abs() != ring {
                    continue;
                }
                let p = at + egui::vec2(dx as f32 * step.x, dy as f32 * step.y);
                // Below and to the right come first at equal distance (the
                // way graphs grow), so ties do not flip between frames.
                let bias = if dy > 0 || (dy == 0 && dx > 0) {
                    0.0
                } else {
                    0.5
                };
                let d = (p - at).length() + bias;
                if fits(p) && best.is_none_or(|(b, _)| d < b) {
                    best = Some((d, p));
                }
            }
        }
        if best.is_some() {
            break;
        }
    }
    best.map_or(at, |(_, p)| p)
}

#[cfg(test)]
mod tests {
    use super::*;

    const SIZE: Vec2 = egui::vec2(180.0, 80.0);

    fn rect(x: f32, y: f32) -> Rect {
        Rect::from_min_size(pos2(x, y), SIZE)
    }

    #[test]
    fn free_spots_are_kept() {
        let at = egui::vec2(0.0, 0.0);
        assert_eq!(free_spot(at, SIZE, &[]), at);
        assert_eq!(free_spot(at, SIZE, &[rect(400.0, 0.0)]), at);
    }

    #[test]
    fn nodes_added_at_one_spot_never_stack() {
        let at = egui::vec2(100.0, 100.0);
        let mut placed: Vec<Rect> = Vec::new();
        for _ in 0..12 {
            let p = free_spot(at, SIZE, &placed);
            let r = Rect::from_min_size(pos2(p.x, p.y), SIZE);
            assert!(
                placed.iter().all(|o| !o.intersects(r)),
                "{p:?} overlaps a node"
            );
            assert!((p - at).length() < 1000.0, "stays near the pointer: {p:?}");
            placed.push(r);
        }
        // The second one goes right under the first.
        let second = free_spot(at, SIZE, &placed[..1]);
        assert!(
            second.y > at.y && (second.x - at.x).abs() < 1.0,
            "{second:?}"
        );
    }
}
