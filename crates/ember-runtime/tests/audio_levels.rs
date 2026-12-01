//! Golden spatial levels of the bundled games.
//!
//! The games were mixed with kira's default spatial attenuation (linear in
//! decibels between 1 m and the source's maximum distance). Audio features
//! added later must not change what they sound like, so this plays each
//! game headless and checks every spatial voice against that curve.

use std::path::PathBuf;
use std::sync::Arc;

use ember_runtime::Simulation;
use ember_runtime::audio::{Audio, Rolloff};
use ember_runtime::core::assets::{AssetSource, FsAssetSource};
use ember_runtime::core::glam::Vec3;
use ember_runtime::core::input::Key;
use ember_runtime::core::project::ProjectManifest;

/// kira 0.12's default spatial attenuation (what the games were mixed with).
fn legacy_gain(distance: f32, max_distance: f32) -> f32 {
    let (min, max) = (1.0f32, max_distance.max(1.01));
    let rel = (distance.clamp(min, max) - min) / (max - min);
    let db = -60.0 + 60.0 * (1.0 - rel);
    if db <= -60.0 {
        0.0
    } else {
        10f32.powf(db / 20.0)
    }
}

/// Plays a game and returns (clip, distance, gain, expected) for every
/// spatial voice observed.
fn play(game: &str, frames: u32, keys: &[Key]) -> Vec<(String, f32, f32, f32)> {
    let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../projects")
        .join(game);
    let manifest = ProjectManifest::load(&dir).unwrap();
    let assets: Arc<dyn AssetSource> = Arc::new(FsAssetSource::new(&dir));
    let mut sim = Simulation::from_scene_path(
        &manifest.startup_scene,
        assets,
        Audio::silent(),
        &manifest.simulation,
    )
    .unwrap();
    sim.configure_audio(&manifest.audio);
    sim.start();
    let mut seen = Vec::new();
    for f in 0..frames {
        for k in keys {
            if f % 240 < 200 {
                sim.state.input.press_key(*k);
            } else {
                sim.state.input.release_key(*k);
            }
        }
        sim.frame(1.0 / 60.0);
        let st = sim.audio_state();
        let listener = Vec3::from_array(st.listener_position);
        for v in &st.voices {
            let (Some(p), Some(g), Some(att)) = (v.world_position, v.spatial_gain, v.attenuation)
            else {
                continue;
            };
            assert_eq!(att.rolloff, Rolloff::LinearDb, "{game}: {}", v.clip);
            assert_eq!(att.min_distance, 1.0, "{game}: {}", v.clip);
            let d = Vec3::from_array(p).distance(listener);
            seen.push((v.clip.clone(), d, g, legacy_gain(d, att.max_distance)));
        }
    }
    seen
}

#[test]
fn bundled_games_keep_their_spatial_levels() {
    for (game, frames, keys) in [
        ("arena", 1800, &[Key::W][..]),
        ("swarm", 3600, &[][..]),
        ("racer", 2400, &[Key::W, Key::Up][..]),
    ] {
        let voices = play(game, frames, keys);
        assert!(!voices.is_empty(), "{game}: no spatial voices observed");
        for (clip, d, gain, expected) in &voices {
            let db = |g: f32| 20.0 * g.max(1.0e-3).log10();
            assert!(
                (db(*gain) - db(*expected)).abs() < 0.1,
                "{game}: `{clip}` at {d:.1} m is {:.2} dB, the game was mixed at {:.2} dB",
                db(*gain),
                db(*expected)
            );
        }
        eprintln!("{game}: {} spatial voice samples match", voices.len());
    }
}
