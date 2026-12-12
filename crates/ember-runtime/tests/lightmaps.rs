//! Baked lightmaps through the scene renderer: a bake of a box standing on a lightmapped
//! floor under the sky gives the floor contact shading next to the box that the sky light
//! alone does not have; the lightmap loads from the scene setting, and moving the box
//! makes its lightmap stale. Then a level of detail under a roof: each level is baked and
//! the drawn level uses its own lightmap; an alpha-tested roof lets the sky through its
//! holes, and area lights reach the bake. One test: the bake runs on worker threads, which
//! must not outlive a GPU test binary running others in parallel. Skips without a GPU
//! adapter.

use ember_runtime::core::assets::FsAssetSource;
use ember_runtime::core::components::MeshLightmap;
use ember_runtime::core::glam::{Vec2, Vec3};
use ember_runtime::core::scene::SceneSettings;
use ember_runtime::core::{
    AlphaMode, Lod, LodLevel, Material, MeshRenderer, MeshSource, Primitive, Transform, World,
};
use ember_runtime::render::{
    SceneRenderer, lightmap_object_id, lightmap_slot, lightmapped_entities, stale_lightmapped_in,
};
use ember_runtime::renderer::{CameraDesc, DebugView, GpuContext, wgpu};

const SIZE: u32 = 96;

fn settings() -> SceneSettings {
    let mut s = SceneSettings::default();
    let env = &mut s.environment;
    env.show_skybox = false;
    env.bloom.enabled = false;
    env.ssao.enabled = false;
    env.fxaa = false;
    env.tonemapping = ember_runtime::core::scene::Tonemapping::None;
    env.lightmaps.texels_per_meter = 6.0;
    env.lightmaps.page_size = 256;
    env.lightmaps.samples = 48;
    env.lightmaps.bounces = 2;
    s
}

fn lightmapped(primitive: Primitive) -> MeshRenderer {
    MeshRenderer {
        lightmap: MeshLightmap {
            enabled: true,
            scale: 1.0,
        },
        ..MeshRenderer::primitive(primitive, Material::default())
    }
}

fn pixel_of(camera: &CameraDesc, p: Vec3) -> (u32, u32) {
    let clip = camera.projection(1.0) * camera.view * p.extend(1.0);
    let ndc = clip.truncate() / clip.w;
    (
        ((ndc.x * 0.5 + 0.5) * SIZE as f32) as u32,
        ((0.5 - ndc.y * 0.5) * SIZE as f32) as u32,
    )
}

fn luma(pixels: &[u8], (x, y): (u32, u32)) -> f32 {
    let mut sum = 0.0;
    for dy in 0..3 {
        for dx in 0..3 {
            let i = (((y + dy - 1) * SIZE + x + dx - 1) * 4) as usize;
            sum += 0.2126 * f32::from(pixels[i])
                + 0.7152 * f32::from(pixels[i + 1])
                + 0.0722 * f32::from(pixels[i + 2]);
        }
    }
    sum / 9.0
}

#[test]
fn lightmaps_bake_load_shade_and_go_stale() {
    let Ok(ctx) = GpuContext::new_headless() else {
        eprintln!("skipping GPU test: no adapter");
        return;
    };
    let dir = tempfile::tempdir().unwrap();
    let assets = FsAssetSource::new(dir.path());
    let mut world = World::new();
    let floor = world.spawn_named("Floor");
    world.insert(floor, lightmapped(Primitive::Plane)).unwrap();
    world
        .insert(
            floor,
            Transform {
                scale: Vec3::new(8.0, 1.0, 8.0),
                ..Transform::default()
            },
        )
        .unwrap();
    let block = world.spawn_named("Block");
    world.insert(block, lightmapped(Primitive::Cube)).unwrap();
    world
        .insert(
            block,
            Transform {
                translation: Vec3::new(0.0, 0.5, 0.0),
                ..Transform::default()
            },
        )
        .unwrap();
    // A mesh that is not lightmapped takes no part.
    let prop = world.spawn_named("Prop");
    world
        .insert(
            prop,
            MeshRenderer::primitive(Primitive::Sphere, Material::default()),
        )
        .unwrap();
    world
        .insert(
            prop,
            Transform {
                translation: Vec3::new(-3.0, 0.5, -3.0),
                ..Transform::default()
            },
        )
        .unwrap();
    world.update_global_transforms();
    let mut settings = settings();
    let mut renderer = SceneRenderer::new(&ctx, wgpu::TextureFormat::Rgba8UnormSrgb).unwrap();
    renderer.set_debug_view(DebugView::IndirectLighting);
    let camera = CameraDesc::look_at(
        Vec3::new(1.5, 5.0, 0.01),
        Vec3::new(1.5, 0.0, 0.0),
        0.9,
        0.1,
        50.0,
    );
    let near = pixel_of(&camera, Vec3::new(0.62, 0.0, 0.0));
    let far = pixel_of(&camera, Vec3::new(3.0, 0.0, 0.0));
    let shoot = |r: &mut SceneRenderer, world: &World, settings: &SceneSettings| {
        r.render_to_rgba(&ctx, world, settings, &assets, camera, &[], &[], SIZE, SIZE)
            .unwrap()
    };
    let before = shoot(&mut renderer, &world, &settings);
    let (near_sky, far_sky) = (luma(&before, near), luma(&before, far));
    assert!(far_sky > 20.0, "the sky lights the floor: {far_sky}");
    assert!(
        (near_sky - far_sky).abs() < 0.08 * far_sky,
        "without a bake the sky light ignores the box: {near_sky} vs {far_sky}"
    );

    let bake = renderer
        .start_lightmap_bake(&ctx, &world, &settings, &assets)
        .unwrap();
    assert_eq!(bake.mesh_count(), 2, "the floor and the box");
    assert_eq!(lightmapped_entities(&world).len(), 2, "not the prop");
    let data = bake.wait().unwrap();
    assert_eq!(data.meshes.len(), 2);
    let path = "scenes/test.lightmap";
    std::fs::create_dir_all(dir.path().join("scenes")).unwrap();
    std::fs::write(dir.path().join(path), data.to_bytes()).unwrap();
    settings.environment.lightmaps.data = Some(path.into());

    let after = shoot(&mut renderer, &world, &settings);
    assert!(renderer.take_errors().is_empty());
    let info = renderer.lightmap_info().expect("lightmaps loaded").clone();
    assert_eq!((info.meshes, info.path.as_str()), (2, path));
    let (near_baked, far_baked) = (luma(&after, near), luma(&after, far));
    assert!(
        (far_baked - far_sky).abs() < 0.15 * far_sky,
        "open floor keeps the sky's light: {far_baked} vs {far_sky}"
    );
    // 12 cm from its side the 1 m box hides roughly a quarter of the
    // cosine-weighted sky, and its own lit face gives back about half of that.
    assert!(
        near_baked < 0.93 * far_baked,
        "the floor next to the box is shaded: {near_baked} vs {far_baked}"
    );
    assert!(renderer.stale_lightmapped(&world).is_empty());
    assert!(stale_lightmapped_in(&world, &data).is_empty());

    // Baked GI off (the editor's show flag) draws without the lightmap.
    renderer.set_baked_gi(false);
    let off = shoot(&mut renderer, &world, &settings);
    assert!((luma(&off, near) - near_sky).abs() < 0.08 * far_sky);
    renderer.set_baked_gi(true);

    // Moving the box makes its lightmap stale; it draws with the sky's light again.
    world.get_mut::<Transform>(block).unwrap().translation.z += 3.0;
    world.update_global_transforms();
    assert_eq!(renderer.stale_lightmapped(&world), vec![block]);
    assert_eq!(stale_lightmapped_in(&world, &data), vec![block]);
    let moved = shoot(&mut renderer, &world, &settings);
    assert!(renderer.take_errors().is_empty());
    // The floor kept its lightmap (still shaded where the box stood).
    assert!(luma(&moved, near) < 0.93 * luma(&moved, far));

    // Clearing the setting unloads the lightmaps.
    settings.environment.lightmaps.data = None;
    let cleared = shoot(&mut renderer, &world, &settings);
    assert!(renderer.lightmap_info().is_none());
    assert!((luma(&cleared, near) - near_sky).abs() < 0.08 * far_sky);

    levels_of_detail_cut_outs_and_area_lights(&ctx, &assets, dir.path());
}

/// A cube with a sphere as level 1 (forced) under a roof that hides the sky: the bake
/// holds both levels, and the drawn sphere takes its own lightmap (dark under the roof)
/// instead of the sky's light. Then the roof becomes alpha-tested with a fully cut-out
/// texture-less material: the sky comes back in the bake.
fn levels_of_detail_cut_outs_and_area_lights(
    ctx: &GpuContext,
    assets: &FsAssetSource,
    root: &std::path::Path,
) {
    let mut world = World::new();
    // A large floor and roof (coarse lightmaps): the sphere between them sees neither
    // the sky above nor below the horizon.
    let coarse = |p: Primitive| {
        let mut mr = lightmapped(p);
        mr.lightmap.scale = 0.1;
        mr
    };
    let floor = world.spawn_named("Floor");
    world.insert(floor, coarse(Primitive::Plane)).unwrap();
    world
        .insert(
            floor,
            Transform {
                scale: Vec3::new(40.0, 1.0, 40.0),
                ..Transform::default()
            },
        )
        .unwrap();
    // A roof facing up hides the sky from everything under it (its back faces stop rays).
    let roof = world.spawn_named("Roof");
    world.insert(roof, coarse(Primitive::Plane)).unwrap();
    world
        .insert(
            roof,
            Transform {
                translation: Vec3::new(0.0, 3.0, 0.0),
                scale: Vec3::new(40.0, 1.0, 40.0),
                ..Transform::default()
            },
        )
        .unwrap();
    let thing = world.spawn_named("Thing");
    world.insert(thing, lightmapped(Primitive::Cube)).unwrap();
    world
        .insert(
            thing,
            Transform {
                translation: Vec3::new(0.0, 1.0, 0.0),
                ..Transform::default()
            },
        )
        .unwrap();
    world
        .insert(
            thing,
            Lod {
                levels: vec![LodLevel {
                    mesh: MeshSource::Primitive(Primitive::Sphere),
                    ..LodLevel::default()
                }],
                force_level: Some(1),
                ..Lod::default()
            },
        )
        .unwrap();
    world.update_global_transforms();
    let mut settings = settings();
    let mut renderer = SceneRenderer::new(ctx, wgpu::TextureFormat::Rgba8UnormSrgb).unwrap();
    renderer.set_debug_view(DebugView::IndirectLighting);
    // From the side, under the roof, at the sphere.
    let camera = CameraDesc::look_at(
        Vec3::new(0.0, 1.0, 3.0),
        Vec3::new(0.0, 1.0, 0.0),
        0.9,
        0.1,
        50.0,
    );
    let centre = pixel_of(&camera, Vec3::new(0.0, 1.0, 0.5));
    let shoot = |r: &mut SceneRenderer, world: &World, settings: &SceneSettings| {
        r.render_to_rgba(ctx, world, settings, assets, camera, &[], &[], SIZE, SIZE)
            .unwrap()
    };
    let unbaked = luma(&shoot(&mut renderer, &world, &settings), centre);
    assert!(
        unbaked > 20.0,
        "the sky lights the sphere unbaked: {unbaked}"
    );

    let input = renderer
        .lightmap_bake_input(ctx, &world, &settings, assets)
        .unwrap();
    let sphere_id = lightmap_object_id(thing, lightmap_slot(Some(1), 0).unwrap());
    let thing_meshes: Vec<_> = input
        .meshes
        .iter()
        .filter(|m| m.id >> 16 == thing.0)
        .map(|m| (m.id, m.lod.map(|l| (l.group, l.level))))
        .collect();
    assert_eq!(
        thing_meshes,
        vec![
            (lightmap_object_id(thing, 0), Some((thing.0, 0))),
            (sphere_id, Some((thing.0, 1))),
        ]
    );
    assert!(input.meshes.iter().all(|m| m.alpha_mask.is_none()));
    assert!(input.lights.is_empty());

    let data = renderer
        .start_lightmap_bake(ctx, &world, &settings, assets)
        .unwrap()
        .wait()
        .unwrap();
    assert!(data.meshes.iter().any(|m| m.id == sphere_id));
    let path = "scenes/lod.lightmap";
    std::fs::write(root.join(path), data.to_bytes()).unwrap();
    settings.environment.lightmaps.data = Some(path.into());
    let baked = luma(&shoot(&mut renderer, &world, &settings), centre);
    assert!(renderer.take_errors().is_empty());
    assert!(stale_lightmapped_in(&world, &data).is_empty());
    assert!(
        baked < 0.5 * unbaked,
        "the drawn level 1 uses its lightmap (dark under the roof): {baked} vs {unbaked}"
    );

    // An alpha-tested roof whose alpha (0.2) is under its cutoff everywhere: rays pass.
    {
        let mut mr = world.get_mut::<MeshRenderer>(roof).unwrap();
        mr.material.alpha_mode = AlphaMode::Mask(0.5);
        mr.material.base_color.w = 0.2;
    }
    // An area light under the roof joins the bake's lights.
    let lamp = world.spawn_named("Lamp");
    world
        .insert(lamp, ember_runtime::core::lighting::AreaLight::default())
        .unwrap();
    world.insert(lamp, Transform::default()).unwrap();
    world.update_global_transforms();
    let input = renderer
        .lightmap_bake_input(ctx, &world, &settings, assets)
        .unwrap();
    let roof_mask = input
        .meshes
        .iter()
        .find(|m| m.id == lightmap_object_id(roof, 0))
        .and_then(|m| m.alpha_mask.clone())
        .expect("the roof is alpha-tested");
    assert!(!roof_mask.covered(Vec2::new(0.3, 0.7)));
    assert!(matches!(
        input.lights.as_slice(),
        [ember_runtime::renderer::lightmap::BakeLight::Area(_)]
    ));
    // Baked without it (its own light is drawn live, and would light the sphere too).
    world.despawn(lamp).unwrap();
    world.update_global_transforms();
    let data = renderer
        .start_lightmap_bake(ctx, &world, &settings, assets)
        .unwrap()
        .wait()
        .unwrap();
    std::fs::write(root.join(path), data.to_bytes()).unwrap();
    // A fresh renderer loads the new file (the old one polls for changes).
    let mut fresh = SceneRenderer::new(ctx, wgpu::TextureFormat::Rgba8UnormSrgb).unwrap();
    fresh.set_debug_view(DebugView::IndirectLighting);
    let open = luma(&shoot(&mut fresh, &world, &settings), centre);
    assert!(
        open > 2.0 * baked,
        "through the cut-out roof the sphere sees the sky: {open} vs {baked}"
    );
}
