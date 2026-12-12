//! File → Render Sequence… end to end: the editor's render job plays the scene being edited
//! (unsaved edits included) with a sequence and writes one PNG per frame, and a cancelled
//! render keeps the frames it wrote. Skips without a GPU adapter. One GPU test per binary
//! (see `rpc_workflow.rs` on parallel Vulkan devices).

use ember_editor::core::EditorCore;
use ember_runtime::core::Transform;
use ember_runtime::core::sequence::{Interp, Sequence, Track, TrackKind, TransformTrack};
use ember_runtime::movie::frame_file;
use ember_runtime::renderer::GpuContext;

const PATH: &str = "assets/sequences/slide.sequence";

fn decode(path: &std::path::Path) -> image::RgbaImage {
    image::open(path)
        .unwrap_or_else(|e| panic!("{}: {e}", path.display()))
        .to_rgba8()
}

#[test]
fn a_sequence_renders_the_edited_scene_to_frames() {
    if let Err(e) = GpuContext::new_headless() {
        eprintln!("skipping sequence render test: {e}");
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let mut core = EditorCore::open(dir.path(), true).unwrap();
    // The new project's cube, renamed without saving: the render sees the edit, so the
    // track finds it by its new name.
    let cube = core
        .world
        .find_by_name("Cube")
        .expect("the template's cube");
    core.rename_entity(cube, "Slider").unwrap();
    let at = core.world.get::<Transform>(cube).unwrap().translation;

    let mut track = TransformTrack::default();
    track.position[0].set_key(0.0, at.x - 1.5, Interp::Linear);
    track.position[0].set_key(0.2, at.x + 1.5, Interp::Linear);
    let seq = Sequence {
        duration: 0.2,
        frame_rate: 10.0,
        tracks: vec![Track {
            name: "Slide".into(),
            target: "Slider".into(),
            muted: false,
            kind: TrackKind::Transform(track),
        }],
        ..Sequence::default()
    };
    core.create_sequence(PATH, Some(&seq)).unwrap();

    let out = dir.path().join("renders/slide");
    let job = core
        .sequence_render_job(PATH, out.clone(), (96, 64), 10, false)
        .unwrap();
    assert_eq!(job.settings.frames, 3, "0, 0.1 and 0.2 s");
    let mut seen = Vec::new();
    let report = job
        .run(&mut |n| {
            seen.push(n);
            true
        })
        .unwrap();
    assert_eq!(report.frames, 3);
    assert_eq!(seen, [1, 2, 3], "progress after every frame");
    assert!(report.video.is_none(), "not asked to encode");
    let frames: Vec<image::RgbaImage> = (0..3).map(|i| decode(&out.join(frame_file(i)))).collect();
    assert!(!out.join(frame_file(3)).exists());
    assert_eq!(frames[0].dimensions(), (96, 64));
    assert_ne!(frames[0], frames[2], "the cube slid across the view");

    // Cancelled after its first frame: that frame stays, the render reports it.
    let out2 = dir.path().join("renders/cancelled");
    let job = core
        .sequence_render_job(PATH, out2.clone(), (96, 64), 10, true)
        .unwrap();
    let report = job.run(&mut |_| false).unwrap();
    assert_eq!(report.frames, 1);
    assert!(out2.join(frame_file(0)).exists());
    assert!(!out2.join(frame_file(1)).exists());
}
