//! Movie mode (`ember_runtime::movie`): a small project is recorded
//! offscreen with an input script; the frames are written in order at the
//! requested size, input reaches the game at the scripted frames, and
//! `game.quit()` ends the recording.
//!
//! One test in its own binary, so no other test's GPU context runs on a
//! parallel thread (some drivers hang when several tear down at once). It
//! skips without a GPU adapter.

use std::sync::Arc;

use ember_runtime::core::assets::{AssetSource, FsAssetSource};
use ember_runtime::core::project::ProjectManifest;
use ember_runtime::movie::{self, MovieSettings, frame_file, parse_input};
use ember_runtime::renderer::GpuContext;

const SCENE: &str = r#"(
  version: 2,
  name: "Movie",
  entities: [
    (
      id: 1,
      name: "Camera",
      transform: (translation: (0.0, 0.0, 6.0), rotation: (0.0, 0.0, 0.0, 1.0), scale: (1.0, 1.0, 1.0)),
      camera: (fov_y_degrees: 60.0, near: 0.1, far: 100.0, primary: true),
    ),
    (
      id: 2,
      name: "Sun",
      transform: (translation: (0.0, 5.0, 0.0), rotation: (-0.5, 0.0, 0.0, 0.866), scale: (1.0, 1.0, 1.0)),
      directional_light: (intensity: 3.0),
    ),
    (
      id: 3,
      name: "Cube",
      transform: (translation: (-2.0, 0.0, 0.0), rotation: (0.0, 0.0, 0.0, 1.0), scale: (1.0, 1.0, 1.0)),
      mesh_renderer: (mesh: Primitive(Cube)),
      script: (path: "scripts/mover.spk"),
    ),
  ],
)"#;

// Moves right while D is held; quits on its 8th frame. Every frame it
// draws the frame number, so the HUD reaches the frames too.
const SCRIPT: &str = r#"
var frames = 0
fn on_update(dt: float) {
    frames += 1
    if input.key_down("D") {
        self.position.x += 1.0
    }
    ui.text(str(frames), vec2(4, 4), 16.0, vec3(1, 1, 1))
    if frames == 8 {
        game.quit()
    }
}
"#;

fn project() -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    std::fs::create_dir_all(root.join("scenes")).unwrap();
    std::fs::create_dir_all(root.join("scripts")).unwrap();
    std::fs::write(
        root.join("ember.project.ron"),
        r#"(name: "Movie", startup_scene: "scenes/main.scene.ron")"#,
    )
    .unwrap();
    std::fs::write(root.join("scenes/main.scene.ron"), SCENE).unwrap();
    std::fs::write(root.join("scripts/mover.spk"), SCRIPT).unwrap();
    dir
}

fn decode(path: &std::path::Path) -> image::RgbaImage {
    image::open(path).unwrap().to_rgba8()
}

#[test]
fn records_frames_with_scripted_input_until_the_game_quits() {
    if let Err(e) = GpuContext::new_headless() {
        eprintln!("skipping movie test: {e}");
        return;
    }
    let game = project();
    let out = tempfile::tempdir().unwrap();
    let assets: Arc<dyn AssetSource> = Arc::new(FsAssetSource::new(game.path()));
    let manifest = ProjectManifest::load(game.path()).unwrap();
    let settings = MovieSettings {
        out_dir: out.path().join("frames"),
        fps: 30,
        frames: 100,
        size: (96, 64),
        scene: None,
        // D is held during frames 3 and 4 only.
        input: parse_input(r#"[(frame: 3, press: "D"), (frame: 5, release: "D")]"#).unwrap(),
    };
    let report = movie::record(assets, &manifest, &settings).unwrap();
    assert_eq!(report.frames, 8, "the game quit on its 8th frame");
    assert!(report.quit);

    let frames: Vec<image::RgbaImage> = (0..8)
        .map(|i| decode(&settings.out_dir.join(frame_file(i))))
        .collect();
    assert!(!settings.out_dir.join(frame_file(8)).exists());
    for f in &frames {
        assert_eq!(f.dimensions(), (96, 64));
    }
    // The cube stands still except while D is held (frames 3 and 4), so
    // only those frames differ from the one before. The HUD counter in the
    // top-left corner changes every frame, so compare below it.
    let moved: Vec<bool> = frames
        .windows(2)
        .map(|w| {
            let below_hud = |img: &image::RgbaImage| -> Vec<u8> {
                img.rows()
                    .skip(24)
                    .flat_map(|r| r.flat_map(|p| p.0))
                    .collect()
            };
            below_hud(&w[0]) != below_hud(&w[1])
        })
        .collect();
    assert_eq!(
        moved,
        [false, false, true, true, false, false, false],
        "frame-to-frame changes below the HUD"
    );
    let hud = |img: &image::RgbaImage| -> Vec<u8> {
        img.rows()
            .take(20)
            .flat_map(|r| r.flat_map(|p| p.0))
            .collect()
    };
    assert_ne!(hud(&frames[0]), hud(&frames[1]), "the HUD is drawn");
}
