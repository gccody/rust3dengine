//! Where and how strongly the scene view shows the game-UI preview.
//!
//! The scene view draws the scene's game UI in edit mode so menus and HUDs can be laid out
//! where the game will show them. Two things made it fight with level editing: the
//! floating tool and view toolbars covered the top of the UI (exactly where HUDs pin
//! scores and health), and a full-screen menu covered the level while placing 3D objects.
//! So the toolbars live in a strip of their own above the image — the image, the game UI
//! laid out at the image's size and the game view while playing all share one rect, and
//! nothing is drawn over the UI's edges — and the preview is hidden while a level is
//! being built: it shows only while the UI itself is edited (a canvas or UI element
//! selected), or always once the toolbar's **UI** button is switched on (then faded unless
//! the UI is edited, View → "Fade game UI unless a UI element is selected"). Testers found
//! a full-screen title menu over the level they were building, at full strength and then,
//! faded, still in the way ([`preview_shown`]).

use egui::{Rect, Vec2 as EVec2};
use ember_runtime::core::ui::UiCanvas;
use ember_runtime::core::{EntityId, World};

/// Height of the scene view's toolbar strip above the image, in points.
pub const TOOLBAR_HEIGHT: f32 = 34.0;

/// Opacity of the game-UI preview while a 3D object is selected.
pub const FADED_ALPHA: f32 = 0.3;

/// Splits the scene view's area into the toolbar strip (top) and the image below it. A
/// view too short for both keeps at least 16 points of image. Without a `toolbar` (playing
/// through the game camera, where the game owns the whole view) the strip is empty.
#[must_use]
pub fn split_toolbar(area: Rect, toolbar: bool) -> (Rect, Rect) {
    let bar_h = if toolbar {
        TOOLBAR_HEIGHT.min((area.height() - 16.0).max(0.0))
    } else {
        0.0
    };
    let bar = Rect::from_min_size(area.min, EVec2::new(area.width(), bar_h));
    let image = Rect::from_min_max(egui::pos2(area.min.x, area.min.y + bar_h), area.max);
    (bar, image)
}

/// Whether the primary selection is the game UI (a canvas or a UI element).
#[must_use]
pub fn editing_ui(world: &World, primary: Option<EntityId>) -> bool {
    primary.is_some_and(|id| {
        world.contains(id)
            && (world.has::<UiCanvas>(id) || super::ui_tools::is_ui_element(world, id))
    })
}

/// The opacity of the game-UI preview in the scene view, or `None` while it is hidden:
/// full while the UI is edited (see [`editing_ui`]); otherwise hidden unless `always`
/// (the toolbar's **UI** button) is on, then [`preview_alpha`].
#[must_use]
pub fn preview_shown(
    world: &World,
    primary: Option<EntityId>,
    always: bool,
    fade: bool,
) -> Option<f32> {
    if editing_ui(world, primary) {
        Some(1.0)
    } else if always {
        Some(preview_alpha(world, primary, fade))
    } else {
        None
    }
}

/// The opacity of the game-UI preview: with `fade` on, full only while the UI is being
/// edited (the primary selection is a canvas or a UI element), faded otherwise — also with
/// nothing selected, so a full-screen title menu never hides the level being built.
#[must_use]
pub fn preview_alpha(world: &World, primary: Option<EntityId>, fade: bool) -> f32 {
    if fade && !editing_ui(world, primary) {
        FADED_ALPHA
    } else {
        1.0
    }
}

/// What a click in the scene view selects.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ClickTarget {
    /// This entity, right away (an icon, or a game-UI element).
    Select(EntityId),
    /// Whatever 3D object is under the pointer (a GPU pick), else `fallback`.
    Pick3d {
        /// The game-UI element under the pointer, selected when no 3D object is hit.
        fallback: Option<EntityId>,
    },
}

/// Decides what a click selects: an entity icon first; then the game-UI element under the
/// pointer, unless the preview is `faded` (a 3D object is being edited), where the 3D
/// object under the pointer wins and the UI element only gets clicks on empty space. So a
/// faded full-screen menu does not take every click meant for the level.
#[must_use]
pub fn click_target(icon: Option<EntityId>, ui_hit: Option<EntityId>, faded: bool) -> ClickTarget {
    match (icon, ui_hit) {
        (Some(id), _) => ClickTarget::Select(id),
        (None, Some(id)) if !faded => ClickTarget::Select(id),
        (None, fallback) => ClickTarget::Pick3d { fallback },
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ember_runtime::core::ui::{UiRect, UiText};

    #[test]
    fn the_toolbar_strip_sits_above_the_image() {
        let area = Rect::from_min_size(egui::pos2(10.0, 20.0), EVec2::new(800.0, 600.0));
        let (bar, image) = split_toolbar(area, true);
        assert_eq!(bar.min, area.min);
        assert_eq!(bar.height(), TOOLBAR_HEIGHT);
        assert_eq!(image.min.y, bar.max.y);
        assert_eq!(image.max, area.max);
        assert_eq!(image.width(), area.width());
        // A tiny view keeps some image.
        let tiny = Rect::from_min_size(egui::Pos2::ZERO, EVec2::new(100.0, 20.0));
        let (bar, image) = split_toolbar(tiny, true);
        assert_eq!(image.height(), 16.0);
        assert_eq!(bar.height(), 4.0);
        let none = Rect::from_min_size(egui::Pos2::ZERO, EVec2::new(100.0, 10.0));
        assert_eq!(split_toolbar(none, true).1, none);
        // Playing through the game camera: the game gets the whole view.
        let (bar, image) = split_toolbar(area, false);
        assert_eq!(image, area);
        assert_eq!(bar.height(), 0.0);
    }

    #[test]
    fn a_faded_preview_lets_clicks_through_to_3d_objects() {
        let (icon, menu) = (EntityId(1), EntityId(2));
        assert_eq!(
            click_target(Some(icon), Some(menu), false),
            ClickTarget::Select(icon)
        );
        assert_eq!(
            click_target(Some(icon), Some(menu), true),
            ClickTarget::Select(icon)
        );
        assert_eq!(
            click_target(None, Some(menu), false),
            ClickTarget::Select(menu)
        );
        assert_eq!(
            click_target(None, Some(menu), true),
            ClickTarget::Pick3d {
                fallback: Some(menu)
            }
        );
        assert_eq!(
            click_target(None, None, false),
            ClickTarget::Pick3d { fallback: None }
        );
    }

    #[test]
    fn the_preview_is_hidden_while_building_unless_switched_on() {
        let mut w = World::new();
        let cube = w.spawn_named("Cube");
        let canvas = w.spawn_named("Canvas");
        w.insert(canvas, UiCanvas::default()).unwrap();
        let text = w.spawn_named("Score");
        w.set_parent(text, Some(canvas)).unwrap();
        w.insert(text, UiRect::default()).unwrap();
        w.insert(text, UiText::default()).unwrap();
        // The default: only while the UI is edited.
        assert_eq!(preview_shown(&w, None, false, true), None);
        assert_eq!(preview_shown(&w, Some(cube), false, true), None);
        assert_eq!(preview_shown(&w, Some(canvas), false, true), Some(1.0));
        assert_eq!(preview_shown(&w, Some(text), false, true), Some(1.0));
        // Switched on: always, faded while building.
        assert_eq!(preview_shown(&w, Some(cube), true, true), Some(FADED_ALPHA));
        assert_eq!(preview_shown(&w, None, true, false), Some(1.0));
        assert!(
            !super::super::state::ViewOptions::default().game_ui_always,
            "the scene view starts with the UI hidden while building"
        );
    }

    #[test]
    fn the_preview_is_full_only_while_the_ui_is_edited() {
        let mut w = World::new();
        let cube = w.spawn_named("Cube");
        let canvas = w.spawn_named("Canvas");
        w.insert(canvas, UiCanvas::default()).unwrap();
        let text = w.spawn_named("Score");
        w.set_parent(text, Some(canvas)).unwrap();
        w.insert(text, UiRect::default()).unwrap();
        w.insert(text, UiText::default()).unwrap();
        assert_eq!(preview_alpha(&w, Some(cube), true), FADED_ALPHA);
        assert_eq!(preview_alpha(&w, Some(cube), false), 1.0, "option off");
        assert_eq!(preview_alpha(&w, Some(canvas), true), 1.0);
        assert_eq!(preview_alpha(&w, Some(text), true), 1.0);
        assert_eq!(
            preview_alpha(&w, None, true),
            FADED_ALPHA,
            "nothing selected"
        );
        assert_eq!(preview_alpha(&w, None, false), 1.0);
        assert_eq!(
            preview_alpha(&w, Some(EntityId(999)), true),
            FADED_ALPHA,
            "deleted"
        );
    }
}
