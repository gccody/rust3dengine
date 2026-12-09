//! Decal entities from scene data to pixels: an active decal paints the floor, an inactive
//! one does not, a textured decal keeps the floor where its texture is transparent, and a
//! decal whose texture is missing is skipped with a reported error instead of covering the
//! floor with a solid box. GPU parts skip without an adapter.

use std::sync::OnceLock;

use ember_runtime::core::assets::{AssetSource, FsAssetSource};
use ember_runtime::core::glam::{Quat, Vec3, Vec4};
use ember_runtime::core::scene::{SceneSettings, Tonemapping};
use ember_runtime::core::{
    Decal, DirectionalLight, EntityId, Inactive, Material, MeshRenderer, Primitive, Transform,
    World,
};
use ember_runtime::render::SceneRenderer;
use ember_runtime::renderer::{CameraDesc, GpuContext, glb::encode_png, wgpu};

const SIZE: u32 = 64;

fn gpu() -> Option<GpuContext> {
    static CTX: OnceLock<Option<GpuContext>> = OnceLock::new();
    CTX.get_or_init(|| match GpuContext::new_headless() {
        Ok(c) => Some(c),
        Err(e) => {
            eprintln!("skipping GPU test: {e}");
            None
        }
    })
    .clone()
}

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

/// A grey floor lit from above, and a 4 m decal projecting down onto it.
fn scene(decal: Decal) -> (World, EntityId) {
    let mut world = World::new();
    let floor = world.spawn_named("Floor");
    let mut t = Transform::from_translation(Vec3::new(0.0, -0.1, 0.0));
    t.scale = Vec3::new(20.0, 0.2, 20.0);
    world.insert(floor, t).unwrap();
    world
        .insert(
            floor,
            MeshRenderer::primitive(Primitive::Cube, Material::color(Vec3::splat(0.8))),
        )
        .unwrap();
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
    let id = world.spawn_named("Decal");
    // Projects along local -Z: rotated to face down.
    let t = Transform {
        rotation: Quat::from_rotation_x(-std::f32::consts::FRAC_PI_2),
        ..Transform::default()
    };
    world.insert(id, t).unwrap();
    world.insert(id, decal).unwrap();
    world.update_global_transforms();
    (world, id)
}

fn red() -> Decal {
    Decal {
        size: Vec3::new(4.0, 4.0, 1.0),
        color: Vec4::new(1.0, 0.0, 0.0, 1.0),
        ..Decal::default()
    }
}

fn shoot(
    renderer: &mut SceneRenderer,
    ctx: &GpuContext,
    world: &World,
    assets: &dyn AssetSource,
) -> Vec<u8> {
    let camera = CameraDesc::look_at(Vec3::new(0.0, 8.0, 0.01), Vec3::ZERO, 0.9, 0.1, 50.0);
    renderer
        .render_to_rgba(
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

fn px(img: &[u8], x: u32, y: u32) -> [u8; 4] {
    let i = ((y * SIZE + x) * 4) as usize;
    [img[i], img[i + 1], img[i + 2], img[i + 3]]
}

fn is_red(p: [u8; 4]) -> bool {
    // Red-dominant (the sun's white highlight adds to every channel).
    p[0] > 60 && p[0] >= p[1].saturating_add(60) && p[1].abs_diff(p[2]) <= 4
}

fn is_grey(p: [u8; 4]) -> bool {
    p[0] > 30 && p[0].abs_diff(p[1]) <= 4 && p[1].abs_diff(p[2]) <= 4
}

#[test]
fn decal_entities_paint_the_floor_unless_inactive() {
    let Some(ctx) = gpu() else {
        return;
    };
    let dir = tempfile::tempdir().unwrap();
    let assets = FsAssetSource::new(dir.path());
    let mut renderer = SceneRenderer::new(&ctx, wgpu::TextureFormat::Rgba8UnormSrgb).unwrap();
    let (mut world, id) = scene(red());
    let img = shoot(&mut renderer, &ctx, &world, &assets);
    let c = SIZE / 2;
    assert!(is_red(px(&img, c, c)), "{:?}", px(&img, c, c));
    assert!(is_grey(px(&img, 2, 2)), "{:?}", px(&img, 2, 2));

    world.insert(id, Inactive {}).unwrap();
    let img = shoot(&mut renderer, &ctx, &world, &assets);
    assert!(is_grey(px(&img, c, c)), "inactive: {:?}", px(&img, c, c));
    assert!(renderer.take_errors().is_empty());
}

#[test]
fn textured_decals_cut_by_alpha_and_missing_textures_skip() {
    let Some(ctx) = gpu() else {
        return;
    };
    let dir = tempfile::tempdir().unwrap();
    // Left half opaque white, right half transparent.
    let mut rgba = Vec::new();
    for _y in 0..8 {
        for x in 0..8 {
            let a = if x < 4 { 255 } else { 0 };
            rgba.extend_from_slice(&[255, 255, 255, a]);
        }
    }
    std::fs::create_dir_all(dir.path().join("decals")).unwrap();
    std::fs::write(
        dir.path().join("decals/half.png"),
        encode_png(8, 8, &rgba).unwrap(),
    )
    .unwrap();
    let assets = FsAssetSource::new(dir.path());
    let mut renderer = SceneRenderer::new(&ctx, wgpu::TextureFormat::Rgba8UnormSrgb).unwrap();
    let (world, _) = scene(Decal {
        texture: Some("decals/half.png".into()),
        ..red()
    });
    let img = shoot(&mut renderer, &ctx, &world, &assets);
    let c = SIZE / 2;
    let (left, right) = (px(&img, c - 6, c), px(&img, c + 6, c));
    assert!(
        is_red(left) != is_red(right) && (is_grey(left) || is_grey(right)),
        "one half painted, the other the floor: {left:?} {right:?}"
    );
    assert!(renderer.take_errors().is_empty());

    let (world, _) = scene(Decal {
        texture: Some("decals/missing.png".into()),
        ..red()
    });
    let img = shoot(&mut renderer, &ctx, &world, &assets);
    assert!(is_grey(px(&img, c, c)), "skipped: {:?}", px(&img, c, c));
    let errors = renderer.take_errors();
    assert!(
        errors.iter().any(|e| e.contains("decals/missing.png")),
        "{errors:?}"
    );
}

#[test]
fn moving_objects_on_their_own_decal_layer_are_skipped() {
    let Some(ctx) = gpu() else {
        return;
    };
    let dir = tempfile::tempdir().unwrap();
    let assets = FsAssetSource::new(dir.path());
    let mut renderer = SceneRenderer::new(&ctx, wgpu::TextureFormat::Rgba8UnormSrgb).unwrap();
    // A crate passing through the decal's box: on decal layer 2 it keeps its own colour
    // while the floor (layer 1) is painted by a decal that paints layer 1 only.
    let decal = Decal {
        cull_mask: ember_runtime::core::decal::STATIC_DECAL_LAYERS,
        size: Vec3::new(4.0, 4.0, 3.0),
        ..red()
    };
    let (mut world, _) = scene(decal);
    let mover = world.spawn_named("Crate");
    world
        .insert(mover, Transform::from_translation(Vec3::new(0.0, 0.5, 0.0)))
        .unwrap();
    let mut mr = MeshRenderer::primitive(Primitive::Cube, Material::color(Vec3::splat(0.8)));
    mr.decal_layers = 0b10;
    world.insert(mover, mr).unwrap();
    world.update_global_transforms();
    let img = shoot(&mut renderer, &ctx, &world, &assets);
    let c = SIZE / 2;
    assert!(is_grey(px(&img, c, c)), "the crate: {:?}", px(&img, c, c));
    // The floor beside the crate, inside the box, is painted.
    assert!(is_red(px(&img, c + 10, c)), "{:?}", px(&img, c + 10, c));
    // On the default layer the crate is painted like everything else.
    world.get_mut::<MeshRenderer>(mover).unwrap().decal_layers = 1;
    let img = shoot(&mut renderer, &ctx, &world, &assets);
    assert!(is_red(px(&img, c, c)), "{:?}", px(&img, c, c));
}

#[test]
fn decals_glow_on_top_of_the_surface() {
    let Some(ctx) = gpu() else {
        return;
    };
    let dir = tempfile::tempdir().unwrap();
    let assets = FsAssetSource::new(dir.path());
    let mut renderer = SceneRenderer::new(&ctx, wgpu::TextureFormat::Rgba8UnormSrgb).unwrap();
    let glow = Decal {
        affect_color: false,
        emission: Vec3::new(0.0, 1.0, 0.0),
        emission_strength: 3.0,
        ..red()
    };
    let (world, _) = scene(glow);
    let img = shoot(&mut renderer, &ctx, &world, &assets);
    let c = SIZE / 2;
    let p = px(&img, c, c);
    assert!(
        p[1] > 250 && p[0] < 250,
        "green glow on the grey floor: {p:?}"
    );
    assert!(is_grey(px(&img, 2, 2)), "{:?}", px(&img, 2, 2));
    assert!(renderer.take_errors().is_empty());
}

#[test]
fn decals_paint_material_assets_with_their_maps() {
    let Some(ctx) = gpu() else {
        return;
    };
    let dir = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(dir.path().join("decals")).unwrap();
    let solid = |rgba: [u8; 4]| encode_png(4, 4, &rgba.repeat(16)).unwrap();
    std::fs::write(dir.path().join("decals/red.png"), solid([255, 0, 0, 255])).unwrap();
    std::fs::write(dir.path().join("decals/green.png"), solid([0, 255, 0, 255])).unwrap();
    std::fs::write(
        dir.path().join("decals/rust.material.ron"),
        "(base_color_texture: \"decals/red.png\", emissive: (1.0, 1.0, 1.0), emissive_strength: 4.0, emissive_texture: \"decals/green.png\")",
    )
    .unwrap();
    let assets = FsAssetSource::new(dir.path());
    let mut renderer = SceneRenderer::new(&ctx, wgpu::TextureFormat::Rgba8UnormSrgb).unwrap();
    // A white decal painting the material: red from its colour map, a green glow from its
    // emission map.
    let (world, _) = scene(Decal {
        size: Vec3::new(4.0, 4.0, 1.0),
        material: Some("decals/rust.material.ron".into()),
        ..Decal::default()
    });
    let img = shoot(&mut renderer, &ctx, &world, &assets);
    let c = SIZE / 2;
    let p = px(&img, c, c);
    assert!(
        p[0] > 60 && p[1] > 200 && p[2] < p[0],
        "red paint + green glow: {p:?}"
    );
    assert!(is_grey(px(&img, 2, 2)), "{:?}", px(&img, 2, 2));
    assert!(
        renderer.take_errors().is_empty(),
        "{:?}",
        renderer.take_errors()
    );
    // A material that does not load leaves the decal's own values (white paint).
    let (world, _) = scene(Decal {
        size: Vec3::new(4.0, 4.0, 1.0),
        material: Some("decals/absent.material.ron".into()),
        ..Decal::default()
    });
    let img = shoot(&mut renderer, &ctx, &world, &assets);
    let p = px(&img, c, c);
    assert!(
        is_grey(p) || p[0].abs_diff(p[2]) <= 4,
        "own white paint: {p:?}"
    );
}
