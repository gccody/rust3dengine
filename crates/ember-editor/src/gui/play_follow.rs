//! "Editor camera follows the player": while playing, the scene view can
//! show the editor's own camera riding along with the player instead of
//! the game camera.
//!
//! Testing a jump placed a minute ago through the game's follow camera
//! hides what a level designer wants to see (the gap from the side, the
//! ledge from above). With this option the view keeps the editor camera,
//! which the designer can orbit and zoom freely, and moves it with the
//! player so it never loses them. Clicking the view still hands keyboard
//! and mouse to the game, and the game's HUD is still drawn. When play
//! stops, the camera returns to where it was before.

use ember_runtime::core::EntityId;
use ember_runtime::core::glam::Vec3;

use super::state::UiState;
use crate::core::EditorCore;
use crate::core::playtest::find_player;

/// Distance range the camera is pulled into when following starts, so the
/// player is neither a speck nor filling the view.
const START_DISTANCE: (f32, f32) = (4.0, 14.0);

/// What following needs between frames.
#[derive(Clone, Debug, Default)]
pub struct FollowState {
    /// The editor camera before following started (restored when play
    /// stops) and whether it was orthographic.
    saved: Option<([f32; 6], bool)>,
    /// The followed player and where it was last frame.
    last: Option<(EntityId, Vec3)>,
    /// This play session already searched for a player (the search walks
    /// every entity, so it runs once per session, again only when the
    /// followed player goes away).
    searched: bool,
}

impl FollowState {
    /// Is the camera following a player now?
    pub fn active(&self) -> bool {
        self.last.is_some()
    }
}

/// Is the scene view looking through the game camera (play mode, View ›
/// Game camera on, not following the player)?
pub fn through_game_camera(core: &EditorCore, ui: &UiState) -> bool {
    core.is_playing() && ui.view.game_camera && !ui.view.follow_player
}

/// Does a click on the scene view hand input to the game, and is the
/// game's HUD drawn? Through the game camera and while following.
pub fn game_owns_view(core: &EditorCore, ui: &UiState) -> bool {
    core.is_playing() && (ui.view.game_camera || ui.view.follow_player)
}

/// Moves the editor camera with the player while following, and puts it
/// back when play stops. Called once per frame.
pub fn update(core: &mut EditorCore, ui: &mut UiState) {
    let st = &mut ui.view_tools.follow;
    if !core.is_playing() {
        if let Some((saved, ortho)) = st.saved.take() {
            core.editor_camera.set_from_array(saved);
            core.editor_camera.ortho = ortho;
        }
        st.last = None;
        st.searched = false;
        return;
    }
    if !ui.view.follow_player {
        // Turned off mid-game: the camera stays where it is (and still
        // goes back when play stops).
        st.last = None;
        return;
    }
    let world = core.active_world();
    let cached = st
        .last
        .map(|(id, _)| id)
        .filter(|id| world.contains(*id) && world.is_active(*id));
    let player = match cached {
        Some(p) => Some(p),
        // The followed player went away (despawned, respawned as a new
        // entity): look again.
        None if st.last.is_some() || !st.searched => {
            st.searched = true;
            find_player(world)
        }
        None => None,
    };
    let Some(player) = player else {
        st.last = None;
        return;
    };
    let pos = world.global_transform(player).translation();
    if !pos.is_finite() {
        return;
    }
    let cam = &mut core.editor_camera;
    if st.saved.is_none() {
        st.saved = Some((cam.to_array(), cam.ortho));
    }
    match st.last {
        Some((id, prev)) if id == player => cam.focus += pos - prev,
        _ => {
            // Start (or a new player after a restart): look at it.
            cam.ortho = false;
            cam.focus = pos;
            cam.distance = cam.distance.clamp(START_DISTANCE.0, START_DISTANCE.1);
        }
    }
    st.last = Some((player, pos));
}

#[cfg(test)]
mod tests {
    use super::*;
    use ember_runtime::core::{Tags, Transform};

    fn setup() -> (tempfile::TempDir, EditorCore, UiState, EntityId) {
        let dir = tempfile::tempdir().unwrap();
        let mut core = EditorCore::open(dir.path(), true).unwrap();
        core.set_audio_enabled(false);
        let p = core
            .create_entity(
                "Hero",
                None,
                Some(Transform::from_translation(Vec3::new(10.0, 1.0, 0.0))),
            )
            .unwrap();
        core.world.insert(p, Tags(vec!["player".into()])).unwrap();
        (dir, core, UiState::default(), p)
    }

    #[test]
    fn the_player_is_looked_up_once_per_play_session() {
        let (_dir, mut core, mut ui, p) = setup();
        ui.view.follow_player = true;
        core.start_play().unwrap();
        update(&mut core, &mut ui);
        assert_eq!(ui.view_tools.follow.last.map(|l| l.0), Some(p));
        // Another entity tagged later is not searched for while the
        // followed one is there.
        let world = core.active_world_mut();
        let other = world.spawn_named("Other");
        world.insert(other, Tags(vec!["player".into()])).unwrap();
        world.update_global_transforms();
        update(&mut core, &mut ui);
        assert_eq!(ui.view_tools.follow.last.map(|l| l.0), Some(p));
        // The followed player goes away: the next one is found.
        core.active_world_mut().despawn(p).unwrap();
        update(&mut core, &mut ui);
        assert_eq!(ui.view_tools.follow.last.map(|l| l.0), Some(other));
        // A session without a player searches once, not every frame, and
        // a new session searches again.
        core.active_world_mut().despawn(other).unwrap();
        update(&mut core, &mut ui);
        assert!(!ui.view_tools.follow.active());
        assert!(ui.view_tools.follow.searched);
        core.stop_play();
        update(&mut core, &mut ui);
        assert!(!ui.view_tools.follow.searched);
    }

    #[test]
    fn the_camera_rides_along_and_returns_when_play_stops() {
        let (_dir, mut core, mut ui, p) = setup();
        ui.view.follow_player = true;
        core.editor_camera.focus = Vec3::new(-3.0, 0.0, 2.0);
        core.editor_camera.distance = 80.0;
        let before = core.editor_camera.to_array();
        update(&mut core, &mut ui);
        assert!(
            !ui.view_tools.follow.active(),
            "nothing to follow in edit mode"
        );
        core.start_play().unwrap();
        assert!(!through_game_camera(&core, &ui));
        assert!(game_owns_view(&core, &ui));
        update(&mut core, &mut ui);
        assert!(ui.view_tools.follow.active());
        assert!(
            core.editor_camera
                .focus
                .abs_diff_eq(Vec3::new(10.0, 1.0, 0.0), 1e-4)
        );
        assert!(core.editor_camera.distance <= START_DISTANCE.1);
        // The user orbits; the player moves 2 m: the offset is kept.
        core.editor_camera.focus += Vec3::Y;
        {
            let w = core.active_world_mut();
            w.get_mut::<Transform>(p).unwrap().translation.x = 12.0;
            w.update_global_transforms();
        }
        update(&mut core, &mut ui);
        assert!(
            core.editor_camera
                .focus
                .abs_diff_eq(Vec3::new(12.0, 2.0, 0.0), 1e-4)
        );
        core.stop_play();
        update(&mut core, &mut ui);
        assert_eq!(core.editor_camera.to_array(), before);
        assert!(!ui.view_tools.follow.active());
    }

    #[test]
    fn without_following_the_game_camera_owns_the_view() {
        let (_dir, mut core, mut ui, _p) = setup();
        core.start_play().unwrap();
        assert!(through_game_camera(&core, &ui));
        let before = core.editor_camera.to_array();
        update(&mut core, &mut ui);
        assert_eq!(core.editor_camera.to_array(), before);
        ui.view.game_camera = false;
        assert!(!game_owns_view(&core, &ui), "a free editor view");
    }
}
