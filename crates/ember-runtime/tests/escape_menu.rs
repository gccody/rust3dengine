//! The Escape default of shipped games, judged on the real sample games.
//!
//! Games with their own pause menu (arena, orbit, the sandbox's UI demo)
//! must keep Escape; games that never look at it (starter, tetris, racer,
//! swarm) get the built-in Resume / Quit menu, so players can leave them.

use std::path::Path;

use ember_runtime::core::assets::FsAssetSource;
use ember_runtime::core::project::{EscapeMenu, ProjectManifest};
use ember_runtime::pause_menu::{escape_use, menu_enabled};
use ember_runtime::simulation::load_input_actions;

/// Does the built-in menu take Escape in `project`, and why not.
fn built_in_menu(project: &str) -> (bool, Option<String>) {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../projects")
        .join(project);
    let manifest = ProjectManifest::load(&dir).unwrap();
    let assets = FsAssetSource::new(&dir);
    let actions = load_input_actions(&assets, &manifest.simulation.input_actions).unwrap();
    let why = escape_use(&assets, &actions);
    (
        menu_enabled(manifest.player.escape_menu, why.as_deref()),
        why,
    )
}

#[test]
fn games_with_their_own_pause_menu_keep_escape() {
    for project in ["arena", "orbit", "sandbox"] {
        let (menu, why) = built_in_menu(project);
        assert!(!menu, "{project} handles Escape itself");
        assert!(why.is_some(), "{project}");
    }
    // The sandbox binds an input action to it; that is found first.
    let (_, why) = built_in_menu("sandbox");
    assert!(why.unwrap().contains("`pause`"));
}

#[test]
fn games_that_ignore_escape_get_the_built_in_menu() {
    for project in ["starter", "tetris", "racer", "swarm"] {
        let (menu, why) = built_in_menu(project);
        assert!(menu, "{project}: {why:?}");
    }
}

#[test]
fn the_manifest_overrides_the_guess() {
    assert!(menu_enabled(
        EscapeMenu::Always,
        Some("scripts/x.spk mentions it")
    ));
    assert!(!menu_enabled(EscapeMenu::Off, None));
}
