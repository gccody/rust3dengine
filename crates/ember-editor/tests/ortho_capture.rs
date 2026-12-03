//! Screenshots through the orthographic editor camera keep sun shadows.
//!
//! Orthographic editor views once put the eye thousands of metres behind
//! the focus; everything measured from the camera position (shadow
//! distance, LOD culling, light importance) then broke and ortho
//! captures lost all sun shadows. This renders the same tower in
//! perspective and orthographic views and compares how dark its shadow
//! is. Skips without a GPU adapter. One GPU test per binary (see
//! `rpc_workflow.rs` on parallel Vulkan devices).

use ember_editor::camera::world_to_screen;
use ember_editor::core::EditorCore;
use ember_editor::host::HeadlessCapture;
use ember_editor::rpc::methods::{CameraChoice, FrameCapture};
use ember_runtime::core::glam::{Quat, Vec2, Vec3};
use ember_runtime::core::{DirectionalLight, MeshRenderer, MeshSource, Primitive, Transform};

const W: u32 = 320;
const H: u32 = 240;

/// Mean luminance of a 5×5 block around a world point in an RGBA capture.
fn luminance_at(core: &EditorCore, pixels: &[u8], p: Vec3) -> f32 {
    let s = world_to_screen(&core.editor_camera.desc(), p, Vec2::new(W as f32, H as f32))
        .expect("point in view");
    let (cx, cy) = (s.x.round() as i64, s.y.round() as i64);
    let mut sum = 0.0;
    let mut n = 0.0;
    for y in cy - 2..=cy + 2 {
        for x in cx - 2..=cx + 2 {
            assert!(x >= 0 && y >= 0 && x < W as i64 && y < H as i64, "{s}");
            let i = ((y as u32 * W + x as u32) * 4) as usize;
            let [r, g, b] = [pixels[i], pixels[i + 1], pixels[i + 2]].map(f32::from);
            sum += 0.2126 * r + 0.7152 * g + 0.0722 * b;
            n += 1.0;
        }
    }
    sum / n
}

fn cube(core: &mut EditorCore, name: &str, t: Transform) {
    let id = core.create_entity(name, None, Some(t)).unwrap();
    core.world
        .insert(
            id,
            MeshRenderer {
                mesh: MeshSource::Primitive(Primitive::Cube),
                ..MeshRenderer::default()
            },
        )
        .unwrap();
}

#[test]
fn orthographic_captures_keep_sun_shadows() {
    let Ok(mut capture) = HeadlessCapture::new() else {
        eprintln!("note: no GPU adapter, orthographic capture not exercised");
        return;
    };
    let dir = tempfile::tempdir().unwrap();
    let mut core = EditorCore::open(dir.path(), true).unwrap();
    core.new_scene("scenes/shadow.scene.ron", "Shadow").unwrap();
    cube(
        &mut core,
        "Floor",
        Transform {
            translation: Vec3::new(0.0, -0.5, 0.0),
            scale: Vec3::new(40.0, 1.0, 40.0),
            ..Transform::default()
        },
    );
    cube(
        &mut core,
        "Tower",
        Transform {
            translation: Vec3::new(0.0, 3.0, 0.0),
            scale: Vec3::new(1.0, 6.0, 1.0),
            ..Transform::default()
        },
    );
    // Sunlight travelling down and towards +X: the tower's shadow falls on +X.
    let light_dir = Vec3::new(1.0, -1.5, 0.3).normalize();
    let sun = core
        .create_entity(
            "Sun",
            None,
            Some(Transform {
                rotation: Quat::from_rotation_arc(Vec3::NEG_Z, light_dir),
                ..Transform::default()
            }),
        )
        .unwrap();
    core.world
        .insert(
            sun,
            DirectionalLight {
                cast_shadows: true,
                ..DirectionalLight::default()
            },
        )
        .unwrap();
    // Where the shadow of the tower's midpoint lands, and a lit point
    // mirrored on the other side.
    let reach = 3.0 / -light_dir.y;
    let shadowed = Vec3::new(light_dir.x * reach, 0.0, light_dir.z * reach);
    let lit = Vec3::new(-shadowed.x, 0.0, -shadowed.z);

    core.editor_camera.focus = Vec3::ZERO;
    core.editor_camera.distance = 18.0;
    core.editor_camera.pitch = 1.1;
    core.editor_camera.yaw = 0.3;
    let mut ratios = Vec::new();
    for ortho in [false, true] {
        core.editor_camera.ortho = ortho;
        let pixels = capture.capture(&core, W, H, CameraChoice::Editor).unwrap();
        let ratio =
            luminance_at(&core, &pixels, shadowed) / luminance_at(&core, &pixels, lit).max(1.0);
        ratios.push(ratio);
    }
    let [persp, ortho] = [ratios[0], ratios[1]];
    assert!(persp < 0.85, "perspective shadow visible: {ratios:?}");
    assert!(ortho < 0.85, "orthographic shadow visible: {ratios:?}");
    assert!((persp - ortho).abs() < 0.15, "same darkness: {ratios:?}");
}
