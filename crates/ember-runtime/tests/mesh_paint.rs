//! Mesh painting from component data to pixels: vertex colours painted onto one instance
//! tint only that instance (its copies of the mesh stay white), and a texture preview (the
//! editor's live texture painting) shows in place of the file until the file changes.
//! One test (the GPU context is created once); it skips without an adapter.

use std::sync::Arc;

use ember_runtime::core::assets::{AssetSource, FsAssetSource};
use ember_runtime::core::glam::Vec3;
use ember_runtime::core::scene::{SceneSettings, Tonemapping};
use ember_runtime::core::vertex_paint::{VertexColors, VertexPaint};
use ember_runtime::core::{DirectionalLight, Material, MeshRenderer, Primitive, Transform, World};
use ember_runtime::render::SceneRenderer;
use ember_runtime::renderer::{CameraDesc, GpuContext, glb::encode_png, wgpu};

const SIZE: u32 = 64;

fn settings() -> SceneSettings {
    let mut s = SceneSettings::default();
    let env = &mut s.environment;
    env.show_skybox = false;
    env.clear_color = Vec3::ZERO;
    env.ibl_intensity = 0.0;
    env.bloom.enabled = false;
    env.ssao.enabled = false;
    env.fxaa = false;
    env.tonemapping = Tonemapping::None;
    s
}

fn px(img: &[u8], x: u32, y: u32) -> [u8; 4] {
    let i = ((y * SIZE + x) * 4) as usize;
    [img[i], img[i + 1], img[i + 2], img[i + 3]]
}

fn is_red(p: [u8; 4]) -> bool {
    p[0] > 60 && p[0] / 2 > p[1] && p[0] / 2 > p[2]
}

fn is_grey(p: [u8; 4]) -> bool {
    let (lo, hi) = (p[0].min(p[1]).min(p[2]), p[0].max(p[1]).max(p[2]));
    hi > 40 && hi - lo <= hi / 3
}

/// Two planes side by side (left x = -2, right x = +2), seen from above.
fn planes(material: &Material) -> World {
    let mut world = World::new();
    for (name, x) in [("Left", -2.0), ("Right", 2.0)] {
        let id = world.spawn_named(name);
        let mut t = Transform::from_translation(Vec3::new(x, 0.0, 0.0));
        t.scale = Vec3::splat(3.5);
        world.insert(id, t).unwrap();
        world
            .insert(
                id,
                MeshRenderer::primitive(Primitive::Plane, material.clone()),
            )
            .unwrap();
    }
    let sun = world.spawn_named("Sun");
    world
        .insert(
            sun,
            Transform::default().looking_at(Vec3::new(0.1, -1.0, 0.05), Vec3::Y),
        )
        .unwrap();
    world
        .insert(
            sun,
            DirectionalLight {
                cast_shadows: false,
                intensity: 1.0,
                ..DirectionalLight::default()
            },
        )
        .unwrap();
    world.update_global_transforms();
    world
}

fn shoot(
    r: &mut SceneRenderer,
    ctx: &GpuContext,
    world: &World,
    assets: &dyn AssetSource,
) -> Vec<u8> {
    let camera = CameraDesc::look_at(Vec3::new(0.0, 8.0, 0.01), Vec3::ZERO, 0.9, 0.1, 50.0);
    r.render_to_rgba(
        ctx,
        world,
        &settings(),
        assets,
        camera,
        &[],
        &[],
        SIZE,
        SIZE,
    )
    .unwrap()
}

#[test]
fn painted_vertex_colours_and_texture_previews_reach_the_pixels() {
    let ctx = match GpuContext::new_headless() {
        Ok(c) => c,
        Err(e) => {
            eprintln!("skipping GPU test: {e}");
            return;
        }
    };
    let dir = tempfile::tempdir().unwrap();
    let assets = FsAssetSource::new(dir.path());
    let mut renderer = SceneRenderer::new(&ctx, wgpu::TextureFormat::Rgba8UnormSrgb).unwrap();

    // Vertex colours on the left plane only.
    let world = planes(&Material::color(Vec3::splat(0.8)));
    let left = world.find_by_name("Left").unwrap();
    let n = ember_runtime::render::primitive_mesh(Primitive::Plane)
        .vertices
        .len();
    {
        let mut mr = world.get_mut::<MeshRenderer>(left).unwrap();
        mr.vertex_paint = VertexPaint {
            parts: vec![VertexColors(Arc::new(vec![[255, 0, 0, 255]; n]))],
        };
    }
    let img = shoot(&mut renderer, &ctx, &world, &assets);
    let (l, r) = (
        px(&img, SIZE / 4, SIZE / 2),
        px(&img, SIZE * 3 / 4, SIZE / 2),
    );
    assert!(is_red(l), "the painted plane is red: {l:?}");
    assert!(is_grey(r), "its twin keeps the mesh's white: {r:?}");
    // A list that does not fit the mesh is ignored.
    {
        let mut mr = world.get_mut::<MeshRenderer>(left).unwrap();
        mr.vertex_paint = VertexPaint {
            parts: vec![VertexColors(Arc::new(vec![[255, 0, 0, 255]; n + 1]))],
        };
    }
    let img = shoot(&mut renderer, &ctx, &world, &assets);
    assert!(is_grey(px(&img, SIZE / 4, SIZE / 2)));

    // A texture preview replaces the file's pixels until the file changes.
    let white = vec![255u8; 8 * 8 * 4];
    let png = encode_png(8, 8, &white).unwrap();
    std::fs::create_dir_all(dir.path().join("textures")).unwrap();
    std::fs::write(dir.path().join("textures/paint.png"), &png).unwrap();
    let mut m = Material::color(Vec3::splat(0.8));
    m.base_color_texture = Some("textures/paint.png".into());
    let world = planes(&m);
    let img = shoot(&mut renderer, &ctx, &world, &assets);
    assert!(is_grey(px(&img, SIZE / 4, SIZE / 2)));
    let red: Vec<u8> = std::iter::repeat_n([255u8, 0, 0, 255], 64)
        .flatten()
        .collect();
    assert!(
        renderer
            .preview_texture(&ctx, &assets, "textures/paint.png", 8, 8, &red)
            .unwrap()
    );
    let img = shoot(&mut renderer, &ctx, &world, &assets);
    assert!(is_red(px(&img, SIZE / 4, SIZE / 2)), "the preview shows");
    assert!(is_red(px(&img, SIZE * 3 / 4, SIZE / 2)), "on every user");
    assert!(
        renderer
            .preview_texture(&ctx, &assets, "textures/paint.png", 8, 8, &red[..10])
            .is_err(),
        "pixels must match the size"
    );
    assert!(
        !renderer
            .preview_texture(&ctx, &assets, "textures/unused.png", 8, 8, &red)
            .unwrap(),
        "a texture nothing draws is left alone"
    );
}
